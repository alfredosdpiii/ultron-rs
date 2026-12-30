//! Tests for `roam_cli::listen` and `--host` / `--public-host` validation & URL rendering.

use roam_cli::args::{ArgsError, Command, parse_roam_args};
use roam_cli::listen::{
    normalize_public_host, render_access_urls, render_local_url, render_proxy_link, render_public_url,
    reverse_proxy_checklist, validate_listen_host,
};
use roam_server::origin::ListenHost;

fn sv(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn cli_listen_host_and_public_host_validation() {
    assert_eq!(validate_listen_host("127.0.0.1"), Ok(ListenHost::Loopback));
    assert_eq!(validate_listen_host("0.0.0.0"), Ok(ListenHost::AnyIpv4));
    assert!(validate_listen_host("localhost").is_err());
    assert!(validate_listen_host("::1").is_err());
    assert!(validate_listen_host("192.168.1.5").is_err());

    assert_eq!(
        normalize_public_host("https://P4.Example.COM:443/path"),
        Ok("p4.example.com".to_owned())
    );
    assert_eq!(normalize_public_host("pi.local.:08443"), Ok("pi.local:8443".to_owned()));
    for bad in [
        "",
        "localhost",
        "foo.localhost",
        "127.0.0.1",
        "0.0.0.0",
        "a@example.com",
        "[::1]",
        "bad.example.com:0",
        "bad.example.com:70000",
    ] {
        assert!(normalize_public_host(bad).is_err(), "must reject `{bad}`");
    }

    let parsed = parse_roam_args(&sv(&[
        "start",
        "--host",
        "0.0.0.0",
        "--public-host",
        "https://Roam.Example.Test:443/foo",
        "--public-host",
        "roam.example.test",
    ]))
    .expect("valid start flags");
    match parsed {
        Command::Start { listen, .. } => {
            assert_eq!(listen.host.as_deref(), Some("0.0.0.0"));
            assert_eq!(listen.public_hosts, vec!["roam.example.test".to_owned()]);
        }
        other => panic!("expected Start, got {other:?}"),
    }

    assert!(matches!(
        parse_roam_args(&sv(&["start", "--host", "localhost"])),
        Err(ArgsError::InvalidHost(_))
    ));
    assert!(matches!(
        parse_roam_args(&sv(&["start", "--public-host", "127.0.0.1"])),
        Err(ArgsError::InvalidPublicHost(_))
    ));
}

#[test]
fn cli_listen_url_rendering_and_reverse_proxy_checklist() {
    assert_eq!(render_local_url("127.0.0.1", 4000), "http://127.0.0.1:4000");
    assert_eq!(render_local_url("0.0.0.0", 4000), "http://127.0.0.1:4000");
    assert_eq!(render_public_url("roam.example.test"), "https://roam.example.test");
    assert_eq!(
        render_proxy_link("http://127.0.0.1:4000/sign-in#tok=abc", "roam.example.test"),
        "https://roam.example.test/sign-in#tok=abc"
    );

    let local_only = render_access_urls("127.0.0.1", 4000, &[]);
    assert_eq!(local_only.primary_url, "http://127.0.0.1:4000");
    assert!(local_only.public_urls.is_empty());

    let proxied = render_access_urls("0.0.0.0", 4000, &["roam.example.test".to_owned()]);
    assert_eq!(proxied.local_url, "http://127.0.0.1:4000");
    assert_eq!(proxied.primary_url, "https://roam.example.test");
    assert_eq!(proxied.public_urls, vec!["https://roam.example.test".to_owned()]);

    let checklist = reverse_proxy_checklist("0.0.0.0", 4000, &["roam.example.test".to_owned()]);
    assert!(checklist.iter().all(|item| item.satisfied));
    assert!(checklist.iter().any(|item| item.id == "tls_termination"));
    assert!(checklist.iter().any(|item| item.id == "websocket_chord"));
    assert!(checklist.iter().any(|item| item.id == "pwa_service_worker"));

    let warn_list = reverse_proxy_checklist("0.0.0.0", 4000, &[]);
    assert!(warn_list.iter().any(|i| i.id == "public_host_list" && !i.satisfied));
}
