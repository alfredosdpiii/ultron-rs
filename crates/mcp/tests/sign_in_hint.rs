//! The `/mcp login` prompt's hint comes from the session's injected environment (`browserReach` of
//! utils/remote-browser.ts over the worker's env), never from this test process's own environment.
//! Expected texts are `unreachableCallbackHint`'s, literally.

use mcp::connection::ConnectionEnv;
use mcp::gateway::sign_in_hint;
use std::collections::HashMap;
use std::sync::Arc;

const LOCAL: &str = concat!(
    "If the browser ends on a page that can't be reached (localhost refused to connect), ",
    "copy that page's full address from the address bar and paste it here.",
);
const SSH: &str = concat!(
    "Ultron is running over SSH, so the browser on your computer may not reach this login's ",
    "callback. If it ends on a page that can't be reached (localhost refused to connect) after ",
    "you sign in, that is expected: copy that page's full address from the address bar and ",
    "paste it here.",
);
const CONTAINER: &str = concat!(
    "Ultron is running in a container, so the browser on your computer may not reach this ",
    "login's callback. If it ends on a page that can't be reached (localhost refused to ",
    "connect) after you sign in, that is expected: copy that page's full address from the ",
    "address bar and paste it here.",
);

fn env_of(vars: &[(&str, &str)]) -> ConnectionEnv {
    let vars: HashMap<String, String> = vars
        .iter()
        .map(|(key, val)| ((*key).to_string(), (*val).to_string()))
        .collect();
    ConnectionEnv {
        var: Some(Arc::new(move |key: &str| vars.get(key).cloned())),
        ..ConnectionEnv::default()
    }
}

#[test]
fn sign_in_hint_reads_injected_env() {
    let base = sign_in_hint(&ConnectionEnv::default());
    assert!(base == LOCAL || base == CONTAINER, "{base}");
    let ssh = if base == CONTAINER { CONTAINER } else { SSH };

    assert_eq!(sign_in_hint(&env_of(&[])), base);
    assert_eq!(
        sign_in_hint(&env_of(&[("SSH_CONNECTION", "10.0.0.1 5 10.0.0.2 22")])),
        ssh
    );
    assert_eq!(sign_in_hint(&env_of(&[("SSH_TTY", "/dev/pts/3")])), ssh);
    assert_eq!(sign_in_hint(&env_of(&[("SSH_TTY", "  ")])), base);
    assert_eq!(sign_in_hint(&env_of(&[("container", "podman")])), CONTAINER);
    assert_eq!(
        sign_in_hint(&env_of(&[
            ("KUBERNETES_SERVICE_HOST", "10.96.0.1"),
            ("SSH_TTY", "/dev/pts/3")
        ])),
        CONTAINER
    );

    for key in [
        config::browser::OAUTH_CALLBACK_HOST_ENV,
        config::browser::LEGACY_OAUTH_CALLBACK_HOST_ENV,
    ] {
        assert_eq!(
            sign_in_hint(&env_of(&[
                (key, "0.0.0.0"),
                ("SSH_TTY", "/dev/pts/3"),
                ("container", "x")
            ])),
            LOCAL
        );
    }
}
