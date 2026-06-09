use anyhow::{Context, Result, bail};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::env;

#[derive(Debug, Deserialize)]
struct Config {
    cloudflare_token: String,
    zone_name: String,
    /// subdomain part only, e.g. "home" for home.example.com
    subdomain: String,
    #[serde(default = "default_ttl")]
    ttl: u32,
    #[serde(default)]
    proxied: bool,
}

fn default_ttl() -> u32 {
    60
}

impl Config {
    fn from_file(path: &str) -> Result<Self> {
        let content = std::fs::read_to_string(path)
            .with_context(|| format!("read config file: {path}"))?;
        toml::from_str(&content).context("parse config file")
    }

    fn from_env() -> Result<Self> {
        Ok(Self {
            cloudflare_token: env::var("CF_API_TOKEN").context("CF_API_TOKEN not set")?,
            zone_name: env::var("CF_ZONE_NAME").context("CF_ZONE_NAME not set")?,
            subdomain: env::var("CF_SUBDOMAIN").context("CF_SUBDOMAIN not set")?,
            ttl: env::var("CF_TTL")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(default_ttl()),
            proxied: env::var("CF_PROXIED")
                .ok()
                .map(|v| matches!(v.to_lowercase().as_str(), "true" | "1" | "yes"))
                .unwrap_or(false),
        })
    }

    fn load() -> Result<Self> {
        let config_path = env::var("DDNS_CONFIG").unwrap_or_else(|_| "config.toml".to_string());
        if std::path::Path::new(&config_path).exists() {
            return Self::from_file(&config_path);
        }
        Self::from_env()
    }

    fn full_record_name(&self) -> String {
        // allow passing the full name or just the subdomain part
        if self.subdomain.ends_with(&self.zone_name) {
            self.subdomain.clone()
        } else {
            format!("{}.{}", self.subdomain, self.zone_name)
        }
    }
}

// ---------- Cloudflare API types ----------

#[derive(Debug, Deserialize)]
struct CfResponse<T> {
    success: bool,
    result: T,
    errors: Vec<CfError>,
}

#[derive(Debug, Deserialize)]
struct CfError {
    code: u32,
    message: String,
}

impl<T> CfResponse<T> {
    fn ok(self) -> Result<T> {
        if self.success {
            return Ok(self.result);
        }
        let msgs: Vec<_> = self
            .errors
            .iter()
            .map(|e| format!("[{}] {}", e.code, e.message))
            .collect();
        bail!("Cloudflare API error: {}", msgs.join("; "))
    }
}

#[derive(Debug, Deserialize)]
struct Zone {
    id: String,
}

#[derive(Debug, Deserialize)]
struct DnsRecord {
    id: String,
    content: String,
}

#[derive(Debug, Serialize)]
struct DnsRecordPayload<'a> {
    #[serde(rename = "type")]
    record_type: &'a str,
    name: &'a str,
    content: &'a str,
    ttl: u32,
    proxied: bool,
}

// ---------- GCP ----------

async fn fetch_gcp_ip(client: &Client) -> Result<String> {
    let ip = client
        .get("http://metadata.google.internal/computeMetadata/v1/instance/network-interfaces/0/access-configs/0/external-ip")
        .header("Metadata-Flavor", "Google")
        .send()
        .await
        .context("connect to GCP metadata server")?
        .error_for_status()
        .context("GCP metadata returned error status")?
        .text()
        .await
        .context("read GCP metadata response")?;
    Ok(ip.trim().to_string())
}

// ---------- Cloudflare ----------

async fn get_zone_id(client: &Client, token: &str, zone_name: &str) -> Result<String> {
    let url = format!(
        "https://api.cloudflare.com/client/v4/zones?name={zone_name}&status=active"
    );
    let zones: Vec<Zone> = client
        .get(&url)
        .bearer_auth(token)
        .send()
        .await
        .context("query Cloudflare zones")?
        .json::<CfResponse<Vec<Zone>>>()
        .await
        .context("parse zones response")?
        .ok()?;

    zones
        .into_iter()
        .next()
        .map(|z| z.id)
        .with_context(|| format!("zone '{zone_name}' not found in Cloudflare"))
}

async fn get_existing_record(
    client: &Client,
    token: &str,
    zone_id: &str,
    name: &str,
) -> Result<Option<DnsRecord>> {
    let url = format!(
        "https://api.cloudflare.com/client/v4/zones/{zone_id}/dns_records?type=A&name={name}"
    );
    let records: Vec<DnsRecord> = client
        .get(&url)
        .bearer_auth(token)
        .send()
        .await
        .context("query DNS records")?
        .json::<CfResponse<Vec<DnsRecord>>>()
        .await
        .context("parse DNS records response")?
        .ok()?;

    Ok(records.into_iter().next())
}

async fn create_record(
    client: &Client,
    token: &str,
    zone_id: &str,
    payload: &DnsRecordPayload<'_>,
) -> Result<()> {
    let url = format!("https://api.cloudflare.com/client/v4/zones/{zone_id}/dns_records");
    client
        .post(&url)
        .bearer_auth(token)
        .json(payload)
        .send()
        .await
        .context("create DNS record")?
        .json::<CfResponse<serde_json::Value>>()
        .await
        .context("parse create response")?
        .ok()?;
    Ok(())
}

async fn update_record(
    client: &Client,
    token: &str,
    zone_id: &str,
    record_id: &str,
    payload: &DnsRecordPayload<'_>,
) -> Result<()> {
    let url = format!(
        "https://api.cloudflare.com/client/v4/zones/{zone_id}/dns_records/{record_id}"
    );
    client
        .put(&url)
        .bearer_auth(token)
        .json(payload)
        .send()
        .await
        .context("update DNS record")?
        .json::<CfResponse<serde_json::Value>>()
        .await
        .context("parse update response")?
        .ok()?;
    Ok(())
}

// ---------- main ----------

#[tokio::main]
async fn main() -> Result<()> {
    let cfg = Config::load().context("load config")?;
    let client = Client::new();

    let ip = fetch_gcp_ip(&client).await?;
    println!("GCP external IP: {ip}");

    let zone_id = get_zone_id(&client, &cfg.cloudflare_token, &cfg.zone_name).await?;
    let record_name = cfg.full_record_name();

    let payload = DnsRecordPayload {
        record_type: "A",
        name: &record_name,
        content: &ip,
        ttl: cfg.ttl,
        proxied: cfg.proxied,
    };

    match get_existing_record(&client, &cfg.cloudflare_token, &zone_id, &record_name).await? {
        Some(rec) if rec.content == ip => {
            println!("{record_name} already points to {ip}, nothing to do");
        }
        Some(rec) => {
            println!("Updating {record_name}: {} → {ip}", rec.content);
            update_record(&client, &cfg.cloudflare_token, &zone_id, &rec.id, &payload).await?;
            println!("Done.");
        }
        None => {
            println!("Creating A record {record_name} → {ip}");
            create_record(&client, &cfg.cloudflare_token, &zone_id, &payload).await?;
            println!("Done.");
        }
    }

    Ok(())
}
