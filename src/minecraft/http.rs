//! Shared HTTP transport for Mojang metadata and binary downloads.
//! Call from worker threads.
use std::{sync::OnceLock, time::Duration};

pub(super) fn validate_metadata_url(url: &str) -> Result<(), String> {
    if url.trim().is_empty() {
        return Err("Missing version metadata URL".into());
    }
    let uri: ureq::http::Uri = url.parse().map_err(|_| "Invalid metadata URL")?;
    if uri.scheme_str() != Some("https")
        || !matches!(
            uri.host(),
            Some("piston-meta.mojang.com" | "launchermeta.mojang.com")
        )
        || uri.authority().is_some_and(|a| a.as_str().contains('@'))
    {
        return Err("Metadata URL must use an official Mojang HTTPS host".into());
    }
    Ok(())
}

pub(crate) fn client() -> &'static ureq::Agent {
    static CLIENT: OnceLock<ureq::Agent> = OnceLock::new();
    CLIENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .max_redirects(0)
            .build()
            .into()
    })
}

pub(super) struct DownloadResponse {
    pub reader: Box<dyn std::io::Read + Send>,
    pub content_length: Option<u64>,
}

pub(super) fn validate_client_url(url: &str) -> Result<(), String> {
    let uri: ureq::http::Uri = url.parse().map_err(|_| "Invalid client download URL")?;
    let official = match uri.host() {
        Some("piston-data.mojang.com" | "launcher.mojang.com") => true,
        Some("s3.amazonaws.com") => uri.path().starts_with("/Minecraft.Download/"),
        _ => false,
    };
    if uri.scheme_str() != Some("https")
        || !official
        || uri.authority().is_some_and(|a| a.as_str().contains('@'))
    {
        return Err("Client URL must use HTTPS and an official Mojang download host".into());
    }
    Ok(())
}

pub(super) fn get_client(url: &str) -> Result<DownloadResponse, String> {
    validate_client_url(url)?;
    get_binary(url)
}

pub(super) fn validate_library_url(url: &str) -> Result<(), String> {
    let uri: ureq::http::Uri = url.parse().map_err(|_| "Invalid library URL")?;
    if !matches!(uri.scheme_str(), Some("https" | "http"))
        || uri.host().is_none()
        || uri.authority().is_some_and(|a| a.as_str().contains('@'))
    {
        return Err("Library URL must be HTTP(S) with a valid host and no credentials".into());
    }
    Ok(())
}

pub(super) fn get_library(url: &str) -> Result<DownloadResponse, String> {
    validate_library_url(url)?;
    get_binary(url)
}

pub(super) fn get_asset_object(url: &str) -> Result<DownloadResponse, String> {
    let uri: ureq::http::Uri = url.parse().map_err(|_| "Invalid asset object URL")?;
    if uri.scheme_str() != Some("https")
        || uri.host() != Some("resources.download.minecraft.net")
        || uri.authority().is_some_and(|a| a.as_str().contains('@'))
        || uri.query().is_some()
    {
        return Err("Asset objects must use the official Mojang HTTPS resource host".into());
    }
    get_binary(url)
}

pub(super) fn get_asset_index(url: &str, limit: u64) -> Result<DownloadResponse, String> {
    validate_metadata_url(url)?;
    let response = get_binary_kind(url, true)?;
    if response.content_length.is_some_and(|length| length > limit) {
        return Err("Asset index exceeds its size limit".into());
    }
    use std::io::Read;
    Ok(DownloadResponse {
        reader: Box::new(response.reader.take(limit + 1)),
        content_length: response.content_length,
    })
}

fn get_binary(url: &str) -> Result<DownloadResponse, String> {
    get_binary_kind(url, false)
}

fn get_binary_kind(url: &str, json: bool) -> Result<DownloadResponse, String> {
    let response = client()
        .get(url)
        .header("User-Agent", concat!("Chunk/", env!("CARGO_PKG_VERSION")))
        .config()
        .timeout_global(Some(Duration::from_secs(600)))
        .timeout_per_read(Some(Duration::from_secs(30)))
        .build()
        .call()
        .map_err(|e| format!("Download request failed: {e}"))?;
    into_download_response(response, json)
}
fn into_download_response(
    response: ureq::http::Response<ureq::Body>,
    json: bool,
) -> Result<DownloadResponse, String> {
    if response.status().as_u16() != 200 {
        return Err(format!("Download returned HTTP {}", response.status()));
    }
    if json {
        if let Some(content_type) = response.headers().get("content-type") {
            let content_type = content_type
                .to_str()
                .map_err(|e| format!("Invalid JSON Content-Type: {e}"))?;
            if !content_type
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("application/json")
            {
                return Err(format!(
                    "Unexpected asset index Content-Type: {content_type}"
                ));
            }
        }
    }
    let content_length = response
        .headers()
        .get("content-length")
        .map(|value| {
            value
                .to_str()
                .map_err(|e| e.to_string())?
                .parse::<u64>()
                .map_err(|e| e.to_string())
        })
        .transpose()
        .map_err(|e| format!("Invalid download Content-Length: {e}"))?;
    let (_, body) = response.into_parts();
    Ok(DownloadResponse {
        reader: Box::new(body.into_reader()),
        content_length,
    })
}

pub(super) fn get_json(url: &str, limit: u64) -> Result<Vec<u8>, String> {
    validate_metadata_url(url)?;
    get_json_response(url, limit)
}
fn get_json_response(url: &str, limit: u64) -> Result<Vec<u8>, String> {
    let client = client();
    let mut response = client
        .get(url)
        .header("Accept", "application/json")
        .header("User-Agent", concat!("Chunk/", env!("CARGO_PKG_VERSION")))
        .call()
        .map_err(|e| format!("Request to {url} failed: {e}"))?;
    if response.status().as_u16() != 200 {
        return Err(format!("JSON request returned HTTP {}", response.status()));
    }
    if let Some(content_type) = response.headers().get("content-type") {
        let content_type = content_type
            .to_str()
            .map_err(|e| format!("Invalid Content-Type: {e}"))?;
        if !content_type
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .eq_ignore_ascii_case("application/json")
        {
            return Err(format!("Unexpected JSON Content-Type: {content_type}"));
        }
    }
    response
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()
        .map_err(|e| format!("Could not read JSON response from {url}: {e}"))
}

/// Adoptium endpoints share the existing agent but have a distinct trust policy.
pub(super) fn get_adoptium_json(url: &str, limit: u64) -> Result<Vec<u8>, String> {
    let uri = secure_uri(url)?;
    if uri.host() != Some("api.adoptium.net") || !uri.path().starts_with("/v3/assets/latest/") {
        return Err("Expected the official Adoptium release API".into());
    }
    get_json_response(url, limit)
}
fn secure_uri(url: &str) -> Result<ureq::http::Uri, String> {
    let uri: ureq::http::Uri = url.parse().map_err(|_| "Invalid Temurin URL")?;
    if uri.scheme_str() != Some("https")
        || uri.authority().is_some_and(|a| a.as_str().contains('@'))
        || uri.port_u16().is_some_and(|p| p != 443)
    {
        return Err("Temurin URLs must use HTTPS without credentials or custom ports".into());
    }
    Ok(uri)
}
pub(super) fn validate_temurin_url(url: &str, redirect: bool) -> Result<(), String> {
    let uri = secure_uri(url)?;
    let path = uri.path();
    let lower = path.to_ascii_lowercase();
    if path.contains("/../")
        || path.contains("/./")
        || ["%2e", "%2f", "%5c"].iter().any(|s| lower.contains(s))
    {
        return Err("Unsafe Temurin URL path".into());
    }
    let github = uri.host() == Some("github.com")
        && [8, 17, 21].iter().any(|m| {
            path.starts_with(&format!("/adoptium/temurin{m}-binaries/releases/download/"))
        })
        && uri.query().is_none();
    let cdn = redirect
        && match uri.host() {
            Some("release-assets.githubusercontent.com") => {
                path.starts_with("/github-production-release-asset/")
            }
            Some("objects.githubusercontent.com") => {
                path.starts_with("/github-production-release-asset-")
            }
            _ => false,
        };
    if !github && !cdn {
        return Err("Temurin archives must come from official Adoptium release assets".into());
    }
    Ok(())
}
pub(super) fn get_temurin_archive(url: &str) -> Result<DownloadResponse, String> {
    validate_temurin_url(url, false)?;
    let mut current = url.to_owned();
    for _ in 0..5 {
        validate_temurin_url(&current, true)?;
        let response = client()
            .get(&current)
            .header("User-Agent", concat!("Chunk/", env!("CARGO_PKG_VERSION")))
            .config()
            .timeout_global(Some(Duration::from_secs(600)))
            .timeout_per_read(Some(Duration::from_secs(30)))
            .build()
            .call()
            .map_err(|e| format!("Temurin download failed: {e}"))?;
        if response.status().is_redirection() {
            let location = response
                .headers()
                .get("location")
                .ok_or("Temurin redirect has no Location")?
                .to_str()
                .map_err(|_| "Invalid Temurin redirect")?;
            validate_temurin_url(location, true)?;
            current = location.into();
        } else {
            return into_download_response(response, false);
        }
    }
    Err("Too many Temurin download redirects".into())
}
