//! [`herdr::release_active`] (what signal handlers call before they exit the process): its own
//! test binary, since it acts on the process's most recent reporter.

mod common;

use std::time::Duration;

use common::{TempDir, fake_herdr, next_request, test_pane};
use herdr::{Reporter, State, release_active};

#[test]
fn release_active_releases_live_reporter() {
    let dir = TempDir::new("herdr-release-active");
    let socket = dir.path().join("herdr.sock");
    let receiver = fake_herdr(&socket);

    let reporter = Reporter::start(&test_pane(&socket), "ultron");
    reporter.state(State::Working, None);
    let working = next_request(&receiver);
    assert_eq!(
        working.get("params").and_then(|params| params.get("state")).and_then(|val| val.as_str()),
        Some("working")
    );

    release_active();
    let released = next_request(&receiver);
    assert_eq!(
        released.get("method").and_then(|val| val.as_str()),
        Some("pane.release_agent")
    );

    // Dropping it afterwards sends nothing more.
    drop(reporter);
    assert!(receiver.recv_timeout(Duration::from_millis(50)).is_err());
}
