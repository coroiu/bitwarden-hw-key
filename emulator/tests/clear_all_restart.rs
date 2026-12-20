//! "Clear all items" must survive an emulator restart: the server reloads its
//! saved copy of the pushed vault at startup.

use bhk_core::SyncSource;
use emulator::desktop::{DesktopStorage, SyncServer};
use push_protocol::Credential;
use std::sync::{Arc, Mutex};

#[test]
fn a_cleared_sync_source_stays_empty_after_a_server_restart() {
    // Its own file: other tests share `./data/credentials.json`.
    let path = std::env::temp_dir().join(format!("bhk-clear-all-{}.json", std::process::id()));
    let storage = Arc::new(Mutex::new(DesktopStorage::at(path).unwrap()));
    let pushed = Credential {
        id: uuid::Uuid::new_v4(),
        name: "GitHub".to_string(),
        username: "user@example.com".to_string(),
        password: "hunter2".to_string(),
        uri: None,
        notes: None,
        passkeys: Vec::new(),
    };
    storage.lock().unwrap().save(&[pushed]).unwrap();

    let server = SyncServer::new("127.0.0.1:0", storage.clone()).unwrap();
    let mut source = server.sync_source();
    assert_eq!(source.sync().unwrap().len(), 1);

    source.clear();

    assert!(source.sync().unwrap().is_empty());
    assert!(server.get_credentials().is_empty());
    let restarted = SyncServer::new("127.0.0.1:0", storage).unwrap();
    assert!(restarted.get_credentials().is_empty());
}
