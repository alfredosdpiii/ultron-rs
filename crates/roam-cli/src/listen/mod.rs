use roam_server::origin::{ListenHost, host_name_of, is_listen_host, public_host_of};
use serde::{Deserialize, Serialize};
use std::net::Ipv4Addr;

pub fn validate_listen_host(raw: &str) -> Result<ListenHost, String> {
    ListenHost::parse(raw).ok_or_else(|| format!("invalid `--host` value `{raw}` (expected `127.0.0.1` or `0.0.0.0`)"))
}

pub fn normalize_public_host(raw: &str) -> Result<String, String> {
    public_host_of(raw).ok_or_else(|| {
        format!("invalid `--public-host` value `{raw}` (expected a public host name like `pi.example.com[:port]`)")
    })
}

pub fn normalize_host_name(raw: &str) -> Option<String> {
    host_name_of(raw)
}

pub fn is_allowed_listen_host(raw: &str) -> bool {
    is_listen_host(raw)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessUrls {
    pub local_url: String,
    pub public_urls: Vec<String>,
    pub primary_url: String,
}

pub fn render_local_url(host: &str, port: u16) -> String {
    let url_host = match host.parse::<Ipv4Addr>() {
        Ok(ip) if ip.is_unspecified() => ListenHost::Loopback.as_str(),
        _ => host,
    };
    format!("http://{url_host}:{port}")
}

pub fn render_public_url(public_host: &str) -> String {
    format!("https://{public_host}")
}

pub fn render_proxy_link(local_link: &str, public_host: &str) -> String {
    let after_scheme = local_link.split_once("://").map_or(local_link, |(_, rest)| rest);
    let path_and_tail = after_scheme
        .find(['/', '?', '#'])
        .map_or("/", |idx| &after_scheme[idx..]);
    format!("https://{public_host}{path_and_tail}")
}

pub fn render_access_urls(host: &str, port: u16, public_hosts: &[String]) -> AccessUrls {
    let local_url = render_local_url(host, port);
    let public_urls: Vec<String> = public_hosts.iter().map(|h| render_public_url(h)).collect();
    let primary_url = public_urls.first().cloned().unwrap_or_else(|| local_url.clone());
    AccessUrls {
        local_url,
        public_urls,
        primary_url,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyChecklistItem {
    pub id: &'static str,
    pub satisfied: bool,
    pub detail: String,
}

pub fn reverse_proxy_checklist(host: &str, port: u16, public_hosts: &[String]) -> Vec<ProxyChecklistItem> {
    let listen = ListenHost::parse(host);
    let has_public = !public_hosts.is_empty();
    let primary = public_hosts.first().map(String::as_str);

    vec![
        ProxyChecklistItem {
            id: "listen_host",
            satisfied: listen.is_some(),
            detail: match listen {
                Some(ListenHost::Loopback) => format!("Bound to loopback only ({host}:{port}); proxy must run locally."),
                Some(ListenHost::AnyIpv4) => format!(
                    "Bound to all IPv4 interfaces ({host}:{port}); external traffic is admitted only for listed public hosts."
                ),
                None => format!("Unsupported listen host `{host}`; use `127.0.0.1` or `0.0.0.0`."),
            },
        },
        ProxyChecklistItem {
            id: "public_host_list",
            satisfied: has_public || listen == Some(ListenHost::Loopback),
            detail: if let Some(first) = primary {
                format!("Public host `{first}` is admitted as https://{first}; proxy must forward the original `Host` header.")
            } else {
                "No `--public-host` configured; only local loopback requests are admitted.".to_owned()
            },
        },
        ProxyChecklistItem {
            id: "tls_termination",
            satisfied: true,
            detail: "Terminate HTTPS/TLS at the reverse proxy or tunnel; Ultron Roam serves plaintext HTTP/1.1 behind it and renders https:// links for public hosts."
                .to_owned(),
        },
        ProxyChecklistItem {
            id: "websocket_chord",
            satisfied: true,
            detail: "Forward `Upgrade: websocket`, `Connection: Upgrade`, `Host`, and `Origin` untouched on `/chord`."
                .to_owned(),
        },
        ProxyChecklistItem {
            id: "pwa_service_worker",
            satisfied: true,
            detail: "Preserve `Service-Worker-Allowed: /`, `Cache-Control: no-cache`, and `Content-Disposition: attachment` on `/sw.js` without adding a `sandbox` CSP."
                .to_owned(),
        },
    ]
}
