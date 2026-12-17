use std::env;
use std::fs;
use std::time::SystemTime;

use rand::prelude::*;

wit_bindgen::generate!({
    path: "../../../wit/p2",
    world: "virt-test",
    generate_all
});

struct VirtTestComponent;

impl Guest for VirtTestComponent {
    fn test_get_env() -> Vec<(String, String)> {
        unreachable!();
    }
    fn test_get_config() -> Vec<(String, String)> {
        unreachable!();
    }
    fn test_file_read(path: String) -> String {
        let vars: Vec<(String, String)> = env::vars().collect();
        let mut rng = rand::rng();
        println!("({:?}) TEST STDOUT - {:?}", SystemTime::now(), vars);
        eprintln!(
            "({:?}) TEST STDERR - {}",
            SystemTime::now(),
            rng.random::<u32>()
        );
        fs::read_to_string(&path).unwrap_or_else(|e| format!("ERR: {:?}", e))
    }
    fn test_fs_op(_op: FsOp) -> Result<String, String> {
        unreachable!();
    }
    fn test_stdio() -> () {
        unimplemented!();
    }
    fn test_http_request(
        _method: String,
        _scheme: Option<String>,
        _authority: String,
        _path_with_query: String,
    ) -> bool {
        unimplemented!();
    }
}

export!(VirtTestComponent);
