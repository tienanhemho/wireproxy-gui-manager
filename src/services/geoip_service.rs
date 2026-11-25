use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct GeoInfo {
    pub location: String,
    pub zip: String,
}

#[derive(Deserialize)]
struct IpApiResponse {
    status: Option<String>,
    country: Option<String>,
    city: Option<String>,
    #[serde(rename = "regionName")]
    region_name: Option<String>,
    #[serde(rename = "countryCode")]
    country_code: Option<String>,
    zip: Option<String>,
}

#[derive(Clone)]
pub struct GeoIPService {
    cache: Arc<Mutex<HashMap<String, GeoInfo>>>,
    inflight: Arc<Mutex<HashSet<String>>>,
}

impl GeoIPService {
    pub fn new() -> Self {
        Self {
            cache: Arc::new(Mutex::new(HashMap::new())),
            inflight: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    pub fn get_location(&self, host: &str, ctx: &egui::Context) -> Option<GeoInfo> {
        if host.is_empty() || host == "—" {
            return None;
        }

        if let Some(info) = self.cache.lock().unwrap().get(host).cloned() {
            return Some(info);
        }

        let should_fetch = {
            let mut inflight = self.inflight.lock().unwrap();
            if inflight.contains(host) {
                false
            } else {
                inflight.insert(host.to_string());
                true
            }
        };

        if should_fetch {
            let host_owned = host.to_string();
            let cache = Arc::clone(&self.cache);
            let inflight = Arc::clone(&self.inflight);
            let ctx = ctx.clone();

            thread::spawn(move || {
                let info = fetch_geoip(&host_owned);
                {
                    let mut c = cache.lock().unwrap();
                    c.insert(host_owned.clone(), info);
                }
                {
                    let mut inf = inflight.lock().unwrap();
                    inf.remove(&host_owned);
                }
                ctx.request_repaint();
            });
        }

        None
    }
}

fn fetch_geoip(host: &str) -> GeoInfo {
    let encoded = utf8_percent_encode(host, NON_ALPHANUMERIC).to_string();
    let url = format!(
        "http://ip-api.com/json/{}?fields=status,country,city,regionName,countryCode,zip&lang=en",
        encoded
    );

    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(8))
        .build();

    let mut location = "Unknown".to_string();
    let mut zip = String::new();

    if let Ok(resp) = agent.get(&url).call() {
        if let Ok(body) = resp.into_string() {
            if let Ok(data) = serde_json::from_str::<IpApiResponse>(&body) {
                if data.status.as_deref() == Some("success") {
                    let city = data.city.unwrap_or_default().trim().to_string();
                    let region = data.region_name.unwrap_or_default().trim().to_string();
                    let ccode = data.country_code.unwrap_or_default().trim().to_string();
                    let country = data.country.unwrap_or_default().trim().to_string();
                    zip = data.zip.unwrap_or_default().trim().to_string();

                    let parts: Vec<&str> = [city.as_str(), region.as_str(), ccode.as_str()]
                        .into_iter()
                        .filter(|s| !s.is_empty())
                        .collect();

                    if !parts.is_empty() {
                        location = parts.join(", ");
                    } else if !country.is_empty() {
                        location = country;
                    }
                }
            }
        }
    }

    GeoInfo { location, zip }
}
