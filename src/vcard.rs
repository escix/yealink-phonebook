#!/usr/bin/env python3
"""
CalDAV Web Manager - connects to a SabreDAV backend
Run: python3 app.py
"""

from flask import Flask, render_template, request, jsonify, redirect, url_for, session
import requests
from requests.auth import HTTPBasicAuth
import xml.etree.ElementTree as ET
from datetime import datetime, timedelta
import uuid
import os
import re

app = Flask(__name__)
app.secret_key = os.environ.get('SECRET_KEY', 'caldav-manager-secret-key-change-me')

# ── CalDAV helpers ──────────────────────────────────────────────────────────

def get_auth():
    return HTTPBasicAuth(session.get('username', ''), session.get('password', ''))

def get_base_url():
    return session.get('caldav_url', '').rstrip('/')

def caldav_request(method, url, **kwargs):
    auth = get_auth()
    headers = kwargs.pop('headers', {})
    headers.setdefault('Content-Type', 'application/xml; charset=utf-8')
    try:
        r = requests.request(method, url, auth=auth, headers=headers,
                             timeout=15, verify=False, **kwargs)
        return r
    except requests.exceptions.RequestException as e:
        return None

def list_calendars():
    """PROPFIND on principal URL to find calendars."""
    url = get_base_url()
    body = """<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"
            xmlns:cs="http://calendarserver.org/ns/">
  <d:prop>
    <d:displayname/>
    <d:resourcetype/>
    <cs:getctag/>
    <c:supported-calendar-component-set/>
  </d:prop>
</d:propfind>"""
    r = caldav_request('PROPFIND', url, data=body, headers={'Depth': '1'})
    if not r:
        return []

    calendars = []
    try:
        root = ET.fromstring(r.text)
        ns = {
            'd': 'DAV:',
            'c': 'urn:ietf:params:xml:ns:caldav',
            'cs': 'http://calendarserver.org/ns/'
        }
        for resp in root.findall('d:response', ns):
            href = resp.findtext('d:href', namespaces=ns)
            rt = resp.find('.//d:resourcetype', ns)
            if rt is not None and rt.find('c:calendar', ns) is not None:
                name = resp.findtext('.//d:displayname', namespaces=ns) or href
                calendars.append({'href': href, 'name': name})
    except ET.ParseError:
        pass
    return calendars

def list_events(calendar_href):
    """REPORT to fetch all VEVENT components."""
    base = get_base_url()
    # Build absolute URL
    if calendar_href.startswith('http'):
        url = calendar_href
    else:
        # relative href – prepend scheme+host
        from urllib.parse import urlparse
        parsed = urlparse(base)
        url = f"{parsed.scheme}://{parsed.netloc}{calendar_href}"

    body = """<?xml version="1.0" encoding="utf-8"?>
<c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:prop>
    <d:getetag/>
    <c:calendar-data/>
  </d:prop>
  <c:filter>
    <c:comp-filter name="VCALENDAR">
      <c:comp-filter name="VEVENT"/>
    </c:comp-filter>
  </c:filter>
</c:calendar-query>"""
    r = caldav_request('REPORT', url, data=body,
                       headers={'Depth': '1', 'Content-Type': 'application/xml; charset=utf-8'})
    if not r:
        return []

    events = []
    try:
        root = ET.fromstring(r.text)
        ns = {'d': 'DAV:', 'c': 'urn:ietf:params:xml:ns:caldav'}
        for resp in root.findall('d:response', ns):
            href = resp.findtext('d:href', namespaces=ns)
            etag = resp.findtext('.//d:getetag', namespaces=ns)
            cal_data = resp.findtext('.//c:calendar-data', namespaces=ns)
            if cal_data:
                event = parse_ical(cal_data)
                if event:
                    event['href'] = href
                    event['etag'] = etag
                    event['raw'] = cal_data
                    events.append(event)
    except ET.ParseError:
        pass
    return events

def parse_ical(ical_text):
    """Very simple iCal parser for VEVENT."""
    def get_val(text, key):
        # Support KEY;PARAM=val:VALUE and KEY:VALUE
        pattern = rf'^{key}(?:;[^:]+)?:(.*)'
        for line in text.splitlines():
            m = re.match(pattern, line, re.IGNORECASE)
            if m:
                return m.group(1).strip()
        return ''

    # Extract VEVENT block
    m = re.search(r'BEGIN:VEVENT(.*?)END:VEVENT', ical_text, re.DOTALL)
    if not m:
        return None
    vevent = m.group(1)

    def fmt_dt(dt_str):
        dt_str = re.sub(r'Z$', '', dt_str).split('T')[0] if dt_str else ''
        try:
            return datetime.strptime(dt_str, '%Y%m%d').strftime('%Y-%m-%d')
        except:
            return dt_str

    uid = get_val(vevent, 'UID')
    summary = get_val(vevent, 'SUMMARY')
    dtstart_raw = get_val(vevent, r'DTSTART')
    dtend_raw = get_val(vevent, r'DTEND')
    description = get_val(vevent, 'DESCRIPTION').replace('\\n', '\n')
    location = get_val(vevent, 'LOCATION')
    rrule = get_val(vevent, 'RRULE')

    return {
        'uid': uid,
        'summary': summary or '(no title)',
        'start': fmt_dt(dtstart_raw),
        'end': fmt_dt(dtend_raw),
        'description': description,
        'location': location,
        'rrule': rrule,
    }

def build_ical(uid, summary, start, end, description='', location=''):
    """Build a minimal iCal string."""
    now = datetime.utcnow().strftime('%Y%m%dT%H%M%SZ')
    start_fmt = start.replace('-', '')
    end_fmt = end.replace('-', '')
    desc_escaped = description.replace('\n', '\\n')
    return f"""BEGIN:VCALENDAR
VERSION:2.0
PRODID:-//CalDAV Web Manager//EN
BEGIN:VEVENT
UID:{uid}
DTSTAMP:{now}
DTSTART;VALUE=DATE:{start_fmt}
DTEND;VALUE=DATE:{end_fmt}
SUMMARY:{summary}
DESCRIPTION:{desc_escaped}
LOCATION:{location}
END:VEVENT
END:VCALENDAR"""

def put_event(calendar_href, uid, ical_data, etag=None):
    """PUT an event."""
    from urllib.parse import urlparse
    base = get_base_url()
    if calendar_href.startswith('http'):
        cal_url = calendar_href
    else:
        parsed = urlparse(base)
        cal_url = f"{parsed.scheme}://{parsed.netloc}{calendar_href}"

    event_url = cal_url.rstrip('/') + f'/{uid}.ics'
    headers = {'Content-Type': 'text/calendar; charset=utf-8'}
    if etag:
        headers['If-Match'] = etag
    return caldav_request('PUT', event_url, data=ical_data.encode('utf-8'), headers=headers)

def delete_event(event_href, etag=None):
    from urllib.parse import urlparse
    base = get_base_url()
    if event_href.startswith('http'):
        url = event_href
    else:
        parsed = urlparse(base)
        url = f"{parsed.scheme}://{parsed.netloc}{event_href}"
    headers = {}
    if etag:
        headers['If-Match'] = etag
    return caldav_request('DELETE', url, headers=headers)


# ── Routes ──────────────────────────────────────────────────────────────────

@app.route('/')
def index():
    if not session.get('caldav_url'):
        return redirect(url_for('login'))
    return render_template('index.html')

@app.route('/login', methods=['GET', 'POST'])
def login():
    error = None
    if request.method == 'POST':
        session['caldav_url'] = request.form['url'].rstrip('/')
        session['username'] = request.form['username']
        session['password'] = request.form['password']
        # Verify connection
        r = caldav_request('PROPFIND', session['caldav_url'],
                           data='<d:propfind xmlns:d="DAV:"><d:prop><d:displayname/></d:prop></d:propfind>',
                           headers={'Depth': '0'})
        if r and r.status_code in (200, 207):
            return redirect(url_for('index'))
        else:
            status = r.status_code if r else 'connection error'
            error = f'Could not connect to SabreDAV server (status: {status}). Check URL and credentials.'
    return render_template('login.html', error=error)

@app.route('/logout')
def logout():
    session.clear()
    return redirect(url_for('login'))

# ── API endpoints ────────────────────────────────────────────────────────────

@app.route('/api/calendars')
def api_calendars():
    if not session.get('caldav_url'):
        return jsonify({'error': 'not logged in'}), 401
    return jsonify(list_calendars())

@app.route('/api/events')
def api_events():
    if not session.get('caldav_url'):
        return jsonify({'error': 'not logged in'}), 401
    href = request.args.get('calendar')
    if not href:
        return jsonify({'error': 'calendar href required'}), 400
    return jsonify(list_events(href))

@app.route('/api/events', methods=['POST'])
def api_create_event():
    if not session.get('caldav_url'):
        return jsonify({'error': 'not logged in'}), 401
    data = request.json
    uid = str(uuid.uuid4())
    ical = build_ical(uid, data['summary'], data['start'], data['end'],
                      data.get('description', ''), data.get('location', ''))
    r = put_event(data['calendar_href'], uid, ical)
    if r and r.status_code in (200, 201, 204):
        return jsonify({'uid': uid, 'status': 'created'})
    status = r.status_code if r else 'error'
    return jsonify({'error': f'Failed to create event (status: {status})'}), 500

@app.route('/api/events/<path:event_href>', methods=['PUT'])
def api_update_event(event_href):
    if not session.get('caldav_url'):
        return jsonify({'error': 'not logged in'}), 401
    data = request.json
    ical = build_ical(data['uid'], data['summary'], data['start'], data['end'],
                      data.get('description', ''), data.get('location', ''))
    r = put_event('', data['uid'], ical)  # will be overridden below
    # Directly PUT to the given href
    from urllib.parse import urlparse
    base = get_base_url()
    href = '/' + event_href
    parsed = urlparse(base)
    url = f"{parsed.scheme}://{parsed.netloc}{href}"
    r = caldav_request('PUT', url, data=ical.encode('utf-8'),
                       headers={'Content-Type': 'text/calendar; charset=utf-8'})
    if r and r.status_code in (200, 201, 204):
        return jsonify({'status': 'updated'})
    return jsonify({'error': f'Failed to update event'}), 500

@app.route('/api/events/delete', methods=['POST'])
def api_delete_event():
    if not session.get('caldav_url'):
        return jsonify({'error': 'not logged in'}), 401
    data = request.json
    r = delete_event(data['href'], data.get('etag'))
    if r and r.status_code in (200, 204):
        return jsonify({'status': 'deleted'})
    return jsonify({'error': 'Failed to delete event'}), 500


if __name__ == '__main__':
    import urllib3
    urllib3.disable_warnings()
    print("CalDAV Web Manager running on http://0.0.0.0:5000")
    app.run(host='0.0.0.0', port=5000, debug=False)
