//! Fetch inline images on the native worker, never through a session host.
use crate::runtime::Response;
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{Client, Url, header, redirect};
use serde_json::{Value, json};
use std::{net::IpAddr, time::Duration};

const MAX_BYTES: usize = 10 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;

pub(super) async fn fetch(args: Value) -> Response {
    let raw = args["url"].as_str().ok_or("Missing image URL")?;
    let url = Url::parse(raw).map_err(|_| "Invalid image URL")?;
    tokio::time::timeout(Duration::from_secs(15), download(url))
        .await
        .map_err(|_| "Image download timed out")?
}

fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !ip.is_private()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && !ip.is_documentation()
                && !matches!(
                    (a, b, c),
                    (0 | 224..=255, _, _)
                        | (100, 64..=127, _)
                        | (192, 0, 0)
                        | (192, 88, 99)
                        | (198, 18..=19, _)
                )
        }
        IpAddr::V6(ip) => {
            // Only global unicast, excluding special assignments, documentation and 6to4.
            let [a, b, ..] = ip.segments();
            (0x2000..=0x3fff).contains(&a)
                && !matches!((a, b), (0x2001, 0..=0x1ff | 0xdb8) | (0x2002 | 0x3fff, _))
        }
    }
}

async fn client(url: &Url) -> Result<Client, String> {
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("Expected an HTTP(S) image URL without credentials".into());
    }
    let host = url.host_str().ok_or("Missing image host")?;
    let port = url.port_or_known_default().ok_or("Missing image port")?;
    let addresses: Vec<_> = tokio::net::lookup_host((host.trim_matches(['[', ']']), port))
        .await
        .map_err(|_| "Could not resolve image host")?
        .collect();
    if addresses.is_empty() || addresses.iter().any(|addr| !public(addr.ip())) {
        return Err("Image host must have only public addresses".into());
    }
    // Pin this hop's checked DNS answers while retaining the hostname for TLS.
    Client::builder()
        .no_proxy()
        .redirect(redirect::Policy::none())
        .resolve_to_addrs(host, &addresses)
        .build()
        .map_err(|_| "Could not initialize image client".into())
}

fn image_type(header: &str) -> Result<String, String> {
    let mime = header
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    match mime.as_str() {
        "image/png" | "image/jpeg" | "image/webp" | "image/gif" | "image/svg+xml" => Ok(mime),
        _ => Err("Unsupported image type".into()),
    }
}

async fn download(mut url: Url) -> Response {
    for _ in 0..=MAX_REDIRECTS {
        let mut response = client(&url)
            .await?
            .get(url.clone())
            .send()
            .await
            .map_err(|_| "Image request failed")?;
        if matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            url = response
                .headers()
                .get(header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .and_then(|location| url.join(location).ok())
                .ok_or("Invalid image redirect")?;
            continue;
        }
        if !response.status().is_success() {
            return Err(format!("Image request failed: {}", response.status()));
        }
        let mime = image_type(
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default(),
        )?;
        if response
            .content_length()
            .is_some_and(|n| n > MAX_BYTES as u64)
        {
            return Err("Image exceeds 10 MiB".into());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| "Could not read image")? {
            if chunk.len() > MAX_BYTES - bytes.len() {
                return Err("Image exceeds 10 MiB".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        return Ok(json!({"mimeType": mime, "data": STANDARD.encode(bytes)}));
    }
    Err("Too many image redirects".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_unicast_only() {
        for ip in [
            "0.0.0.0",
            "10.0.0.1",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.1.1",
            "192.168.1.1",
            "198.19.0.1",
            "203.0.113.1",
            "224.0.0.1",
            "240.0.0.1",
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "64:ff9b::1",
            "fc00::1",
            "fe80::1",
            "2001:db8::1",
            "2002:7f00:1::1",
            "ff02::1",
        ] {
            assert!(!public(ip.parse().unwrap()), "{ip}");
        }
        assert!(public("8.8.8.8".parse().unwrap()));
        assert!(public("2606:4700:4700::1111".parse().unwrap()));
    }

    #[tokio::test]
    async fn rejects_unsafe_targets_before_connecting() {
        for raw in [
            "file:///tmp/image.png",
            "http://user:pass@8.8.8.8/",
            "http://2130706433",
            "https://[::1]",
            "http://[::ffff:7f00:1]",
        ] {
            assert!(client(&Url::parse(raw).unwrap()).await.is_err(), "{raw}");
        }
    }

    #[test]
    fn allowlisted_types_only() {
        assert_eq!(
            image_type("Image/SVG+xml; charset=utf-8").unwrap(),
            "image/svg+xml"
        );
        for mime in ["image/png", "image/jpeg", "image/gif", "image/webp"] {
            assert_eq!(image_type(mime).unwrap(), mime);
        }
        for mime in ["", "text/html", "image/bmp", "image/pngx"] {
            assert!(image_type(mime).is_err());
        }
    }
}
