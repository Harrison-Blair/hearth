use std::fs;

use hearth_backend::devices::DeviceStore;

use crate::support::{Client, Hearth, Model};

/// Written by the Python version. The token is `token-from-python`.
pub const PYTHON_FILE: &str = "\
desk: 60cba1f8b4c9b1ccc5a9ba249f51993c1d7181e4709661bcf0b695f5484c1b61
'on': 0000000000000000000000000000000000000000000000000000000000000000
";

#[test]
fn a_file_from_python_works_and_keeps_its_other_entries() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("devices.yaml");
    fs::write(&path, PYTHON_FILE).unwrap();
    let store = DeviceStore::new(&path);
    assert!(store.verify("desk", "token-from-python").unwrap());
    assert!(!store.verify("desk", "another-token").unwrap());

    let token = store.add("kitchen").unwrap();
    store.remove("on").unwrap();
    assert!(store.verify("kitchen", &token).unwrap());
    assert!(store.verify("desk", "token-from-python").unwrap());
    assert!(!fs::read_to_string(&path).unwrap().contains(&token));
}

#[test]
fn a_device_is_added_once_and_removed_once() {
    let folder = tempfile::tempdir().unwrap();
    // The folder does not exist yet.
    let path = folder.path().join("config/devices.yaml");
    let store = DeviceStore::new(&path);
    store.add("desk").unwrap();
    let error = store.add("desk").unwrap_err().to_string();
    assert_eq!(error, "device 'desk' already exists");
    store.remove("desk").unwrap();
    assert!(!fs::read_to_string(&path).unwrap().contains("desk"));
    let error = store.remove("desk").unwrap_err().to_string();
    assert_eq!(error, "device 'desk' does not exist");
}

#[test]
fn a_damaged_file_is_an_error_and_stays_as_it_is() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("devices.yaml");
    for text in ["- desk\n", "desk: [secret-hash\n"] {
        fs::write(&path, text).unwrap();
        let error = DeviceStore::new(&path).add("desk").unwrap_err().to_string();
        assert!(error.contains("devices.yaml"), "{error}");
        assert!(!error.contains("secret-hash"), "{error}");
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }
}

#[tokio::test]
async fn the_running_server_sees_a_removed_device() {
    let hearth = Hearth::start(&Model::replying(&["welcome"]).await).await;
    let token = hearth.devices().add("desk").unwrap();
    let mut first = Client::connect(&hearth.url()).await;
    first.hello("desk", &token).await;
    assert_eq!(first.ask("t1", "hello").await.unwrap(), "welcome");

    hearth.devices().remove("desk").unwrap();
    let mut second = Client::connect(&hearth.url()).await;
    second.hello("desk", &token).await;
    assert_eq!(second.close_code().await, 4401);
    // An open connection stays open.
    assert_eq!(first.ask("t2", "hello").await.unwrap(), "welcome");
}
