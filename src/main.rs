/*
MIT License
Copyright (c) 2022 Tyler Watson <tyler@tw.id.au>

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
*/

mod vcard;

use crate::vcard::{prop_value, ContactFetcher, VcardError};
use minidom::Element;
use rocket::{
    fairing::AdHoc,
    http::Status,
    response::content::RawXml,
    serde::{json::Json, Deserialize},
    State,
};
use serde::Serialize;
use tracing::{error, info, warn};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};
use url::Url;

#[macro_use]
extern crate rocket;

#[derive(Deserialize, Clone)]
#[serde(crate = "rocket::serde")]
struct Config {
    /// URL of the VCF file to fetch contacts from
    vcf_url: String,
    
    /// Cache duration in seconds (default: 300 = 5 minutes)
    #[serde(default = "default_cache_duration")]
    cache_duration_secs: u64,
    
    /// HTTP request timeout in seconds (default: 30)
    #[serde(default = "default_timeout")]
    timeout_secs: u64,
    
    /// Include contacts without phone numbers (default: false)
    #[serde(default)]
    include_no_phone: bool,
}

fn default_cache_duration() -> u64 {
    300 // 5 minutes
}

fn default_timeout() -> u64 {
    30
}

#[derive(Serialize)]
#[serde(crate = "rocket::serde")]
struct HealthResponse {
    status: String,
    version: String,
    cache_age_secs: Option<u64>,
    contact_count: Option<usize>,
}

#[derive(Serialize)]
#[serde(crate = "rocket::serde")]
struct ErrorResponse {
    error: String,
    message: String,
}

/// Health check endpoint
#[get("/health")]
async fn health(fetcher: &State<ContactFetcher>, config: &State<Config>) -> Json<HealthResponse> {
    let url: Url = match config.vcf_url.parse() {
        Ok(u) => u,
        Err(_) => {
            return Json(HealthResponse {
                status: "unhealthy".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                cache_age_secs: None,
                contact_count: None,
            });
        }
    };

    match fetcher.get_contacts(&url).await {
        Ok(contacts) => Json(HealthResponse {
            status: "healthy".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            cache_age_secs: None, // Could be enhanced to track this
            contact_count: Some(contacts.len()),
        }),
        Err(_) => Json(HealthResponse {
            status: "unhealthy".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            cache_age_secs: None,
            contact_count: None,
        }),
    }
}

/// Force refresh the contact cache
#[post("/refresh")]
async fn refresh(
    fetcher: &State<ContactFetcher>,
    config: &State<Config>,
) -> Result<Json<HealthResponse>, Status> {
    let url: Url = config
        .vcf_url
        .parse()
        .map_err(|_| Status::InternalServerError)?;

    match fetcher.refresh(&url).await {
        Ok(contacts) => {
            info!("Cache manually refreshed with {} contacts", contacts.len());
            Ok(Json(HealthResponse {
                status: "refreshed".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                cache_age_secs: Some(0),
                contact_count: Some(contacts.len()),
            }))
        }
        Err(e) => {
            error!("Failed to refresh cache: {}", e);
            Err(Status::InternalServerError)
        }
    }
}

/// Main directory endpoint - returns Yealink XML format
#[get("/")]
async fn index(
    config: &State<Config>,
    fetcher: &State<ContactFetcher>,
) -> Result<RawXml<String>, Status> {
    let url: Url = config.vcf_url.parse().map_err(|e| {
        error!("Invalid VCF URL '{}': {}", config.vcf_url, e);
        Status::InternalServerError
    })?;

    let cards = fetcher.get_contacts(&url).await.map_err(|e| {
        error!("Failed to get contacts: {}", e);
        match e {
            VcardError::FetchError(_) => Status::BadGateway,
            VcardError::InvalidUrl(_) => Status::InternalServerError,
            VcardError::ParseError | VcardError::NoContacts => Status::UnprocessableEntity,
        }
    })?;

    let mut builder = Element::builder("IPPhoneDirectory", "");
    let mut added_count = 0;
    let mut skipped_count = 0;

    for card in cards {
        let name = prop_value(&card.properties, "FN");
        let tel = prop_value(&card.properties, "TEL");

        // Skip contacts without names
        let name = match name {
            Some(n) if !n.is_empty() => n,
            _ => {
                skipped_count += 1;
                warn!("Skipping contact without name");
                continue;
            }
        };

        // Handle contacts without phone numbers based on config
        let tel = match tel {
            Some(t) if !t.is_empty() => t,
            _ => {
                if !config.include_no_phone {
                    skipped_count += 1;
                    continue;
                }
                "" // Include with empty phone number if configured
            }
        };

        builder = builder.append(
            Element::builder("DirectoryEntry", "")
                .append(Element::builder("Name", "").append(name))
                .append(Element::builder("Telephone", "").append(tel)),
        );
        added_count += 1;
    }

    info!(
        "Generated directory with {} entries ({} skipped)",
        added_count, skipped_count
    );

    Ok(RawXml(String::from(&builder.build())))
}

/// Catch-all for 404 errors
#[catch(404)]
fn not_found() -> Json<ErrorResponse> {
    Json(ErrorResponse {
        error: "Not Found".to_string(),
        message: "The requested resource was not found".to_string(),
    })
}

/// Catch-all for 500 errors
#[catch(500)]
fn internal_error() -> Json<ErrorResponse> {
    Json(ErrorResponse {
        error: "Internal Server Error".to_string(),
        message: "An internal error occurred. Please check the logs.".to_string(),
    })
}

/// Catch-all for 502 errors
#[catch(502)]
fn bad_gateway() -> Json<ErrorResponse> {
    Json(ErrorResponse {
        error: "Bad Gateway".to_string(),
        message: "Failed to fetch contacts from the configured VCF URL".to_string(),
    })
}

#[launch]
fn launch() -> rocket::Rocket<rocket::Build> {
    // Initialize tracing/logging
    tracing_subscriber::registry()
        .with(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .with(tracing_subscriber::fmt::layer())
        .init();

    info!("Starting yealink-phonebook v{}", env!("CARGO_PKG_VERSION"));

    let rocket = rocket::build()
        .mount("/", routes![index, health, refresh])
        .register("/", catchers![not_found, internal_error, bad_gateway])
        .attach(AdHoc::config::<Config>());

    let figment = rocket.figment();
    let config = figment.extract::<Config>().unwrap_or_else(|e| {
        error!("Configuration error: {}", e);
        panic!("Failed to load configuration. Please check your Rocket.toml or environment variables.");
    });

    // Validate VCF URL
    if let Err(e) = config.vcf_url.parse::<Url>() {
        error!("Invalid VCF URL '{}': {}", config.vcf_url, e);
        panic!("VCF URL must be a valid URL (e.g., https://example.com/contacts.vcf)");
    }

    info!("Configuration:");
    info!("  VCF URL: {}", config.vcf_url);
    info!("  Cache duration: {}s", config.cache_duration_secs);
    info!("  Request timeout: {}s", config.timeout_secs);
    info!("  Include contacts without phone: {}", config.include_no_phone);

    // Initialize contact fetcher with caching
    let fetcher = ContactFetcher::new(config.cache_duration_secs, config.timeout_secs);

    rocket.manage(fetcher)
}
