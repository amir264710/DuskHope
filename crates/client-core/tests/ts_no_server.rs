//! Connecting to a TeamSpeak address with nothing behind it must fail cleanly, not hang.
use std::time::{Duration, Instant};

use duskhope_client_core::Client;

#[test]
fn unreachable_teamspeak_server_errors() {
    let id = std::env::temp_dir().join(format!("duskhope-ts-id-{}.json", std::process::id()));
    std::env::set_var("DUSKHOPE_TS_IDENTITY", &id);
    let t = Instant::now();
    let r = Client::connect_teamspeak("127.0.0.1:59987", "tester", "", || {});
    let e = r.err().expect("must fail");
    eprintln!("error after {:?}: {e:#}", t.elapsed());
    assert!(t.elapsed() < Duration::from_secs(95));
    assert!(id.exists(), "identity should have been created and saved");
    let _ = std::fs::remove_file(id);
}
