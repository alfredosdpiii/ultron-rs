//! Which backend a process uses: `memory.backend`, else memorantado once its server answers (kept), else Hindsight.

use crate::fake::FakeMemorantado;
use crate::tempdir::TempDir;
use memorantado::resolve::{Backend, Choice, Endpoint, Hindsight, answers, memorantado_url, remembered};
use memorantado::{DEFAULT_MEMORANTADO_URL, ReqwestTransport};
use ultron_json::JsonValue;

fn manager(global: &str) -> (TempDir, config::settings::SettingsManager) {
    let dir = crate::tempdir::create();
    let agent = dir.path().join("agent");
    std::fs::create_dir_all(&agent).unwrap();
    std::fs::write(agent.join("settings.json"), global).unwrap();
    let settings = config::settings::SettingsManager::create(dir.path(), &agent, false);
    (dir, settings)
}

#[test]
fn url_resolution_precedence() {
    assert_eq!(memorantado_url(None, None).as_deref(), Some(DEFAULT_MEMORANTADO_URL));
    assert_eq!(
        memorantado_url(None, Some("http://m:1/")).as_deref(),
        Some("http://m:1")
    );
    assert_eq!(
        memorantado_url(Some("http://e:2"), Some("http://m:1")).as_deref(),
        Some("http://e:2")
    );
    assert_eq!(memorantado_url(Some("OFF"), Some("http://m:1")), None);
    assert_eq!(Choice::parse(" Memorantado "), Some(Choice::Memorantado));
    assert_eq!(Choice::parse("other"), None);
}

fn agent(dir: &TempDir) -> std::path::PathBuf {
    dir.path().join("agent")
}

fn up_endpoint(backend: Backend) -> Endpoint {
    match backend {
        Backend::Memorantado { endpoint, up: true } => endpoint,
        other => panic!("not memorantado (up): {other:?}"),
    }
}

#[test]
fn backend_selection_and_detection() {
    let none = |_: &str| None;
    let up = |_: &str| true;
    let down = |_: &str| false;
    let (unset_dir, unset) = manager("{}");
    assert_eq!(
        Endpoint::choose(&none, &unset, &agent(&unset_dir), Hindsight::Default, &down),
        Backend::Hindsight
    );
    assert_eq!(remembered(&agent(&unset_dir)), None, "nothing detected, nothing kept");
    assert_eq!(
        Endpoint::choose(&none, &unset, &agent(&unset_dir), Hindsight::Off, &up),
        Backend::Off,
        "memory turned off"
    );
    let endpoint = up_endpoint(Endpoint::choose(
        &none,
        &unset,
        &agent(&unset_dir),
        Hindsight::Default,
        &up,
    ));
    assert_eq!(endpoint.url, DEFAULT_MEMORANTADO_URL);
    assert_eq!(endpoint.project, "ultron");

    let probed = |_: &str| -> bool { panic!("no detection over an explicit Hindsight") };
    let (fresh_dir, fresh) = manager("{}");
    assert_eq!(
        Endpoint::choose(&none, &fresh, &agent(&fresh_dir), Hindsight::Set, &probed),
        Backend::Hindsight
    );
    assert_eq!(remembered(&agent(&fresh_dir)), None);

    let (hindsight_dir, hindsight) = manager(r#"{"memory": {"backend": "hindsight"}}"#);
    assert_eq!(
        Endpoint::choose(&none, &hindsight, &agent(&hindsight_dir), Hindsight::Default, &up),
        Backend::Hindsight
    );
    assert_eq!(
        remembered(&agent(&hindsight_dir)),
        None,
        "an explicit backend is not detected"
    );

    let (picked_dir, picked) =
        manager(r#"{"memory": {"backend": "memorantado"}, "memorantadoUrl": "http://m:9"}"#);
    let endpoint = up_endpoint(Endpoint::choose(
        &none,
        &picked,
        &agent(&picked_dir),
        Hindsight::Off,
        &up,
    ));
    assert_eq!(endpoint.url, "http://m:9");

    let env = |name: &str| match name {
        "ULTRON_LSP" => Some("off".to_string()),
        "ULTRON_MEMORANTADO_URL" => Some("off".to_string()),
        _ => None,
    };
    assert_eq!(
        Endpoint::choose(&env, &picked, &agent(&picked_dir), Hindsight::Default, &up),
        Backend::Off,
        "memorantado chosen but turned off: no memory, not Hindsight"
    );
    let project = |name: &str| (name == "ULTRON_MEMORANTADO_PROJECT").then(|| "work".to_string());
    assert_eq!(
        up_endpoint(Endpoint::choose(
            &project,
            &picked,
            &agent(&picked_dir),
            Hindsight::Default,
            &up
        ))
        .project,
        "work"
    );
}

/// The split-store fix: once memorantado is the backend (set, or detected and kept in the agent dir), a server that
/// does not answer pauses memory with a notice and Hindsight is never used instead.
#[test]
fn outage_pauses_instead_of_hindsight() {
    let none = |_: &str| None;
    let up = |_: &str| true;
    let down = |_: &str| false;

    let (unset_dir, unset) = manager("{}");
    up_endpoint(Endpoint::choose(
        &none,
        &unset,
        &agent(&unset_dir),
        Hindsight::Default,
        &up,
    ));
    assert_eq!(remembered(&agent(&unset_dir)), Some(Choice::Memorantado));
    let paused = Endpoint::choose(&none, &unset, &agent(&unset_dir), Hindsight::Default, &down);
    let Backend::Memorantado { endpoint, up: false } = &paused else {
        panic!("a detected memorantado that is down must pause memory, not use Hindsight: {paused:?}");
    };
    assert_eq!(paused.memorantado(), Some(endpoint));
    let notice = endpoint.paused_notice();
    assert!(
        notice.contains("Memory is paused") && notice.contains(DEFAULT_MEMORANTADO_URL),
        "{notice}"
    );
    assert!(matches!(
        Endpoint::choose(&none, &unset, &agent(&unset_dir), Hindsight::Set, &down),
        Backend::Memorantado { up: false, .. }
    ));
    assert_eq!(
        Endpoint::choose(&none, &unset, &agent(&unset_dir), Hindsight::Off, &down),
        Backend::Off
    );
    let mut hindsight = config::settings::SettingsManager::create(
        unset_dir.path(),
        &agent(&unset_dir),
        false,
    );
    hindsight.set_global_nested("memory", "backend", Some(JsonValue::from("hindsight")));
    assert_eq!(
        Endpoint::choose(&none, &hindsight, &agent(&unset_dir), Hindsight::Default, &up),
        Backend::Hindsight
    );

    let (picked_dir, picked) = manager(r#"{"memory": {"backend": "memorantado"}}"#);
    assert!(matches!(
        Endpoint::choose(&none, &picked, &agent(&picked_dir), Hindsight::Default, &down),
        Backend::Memorantado { up: false, .. }
    ));
    assert_eq!(remembered(&agent(&picked_dir)), None);
}

#[test]
fn health_check_over_loopback() {
    let fake = FakeMemorantado::new();
    let url = fake.serve();
    let transport = ReqwestTransport::new().unwrap();
    assert!(answers(&transport, &url));
    let closed = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    assert!(!answers(&transport, &format!("http://127.0.0.1:{port}")));
}
