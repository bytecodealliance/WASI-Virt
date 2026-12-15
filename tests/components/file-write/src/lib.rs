//! A test component that writes files, for the `file-write` test expectation.
use std::fs;

wit_bindgen::generate!({
    path: "../../../wit/p2",
    world: "virt-test",
    generate_all
});

struct VirtTestComponent;

impl Guest for VirtTestComponent {
    fn test_get_env() -> Vec<(String, String)> {
        unimplemented!();
    }
    fn test_get_config() -> Vec<(String, String)> {
        unimplemented!();
    }
    fn test_file_read(_path: String) -> String {
        unimplemented!();
    }
    fn test_file_write(path: String, contents: String) -> Result<(), String> {
        fs::write(&path, contents).map_err(|err| format!("writing {path}: {err:?}"))
    }
    fn test_stdio() -> () {
        unimplemented!();
    }
}

export!(VirtTestComponent);
