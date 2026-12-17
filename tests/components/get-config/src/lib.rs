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
        wasi::config::store::get_all().unwrap()
    }
    fn test_file_read(_path: String) -> String {
        unimplemented!();
    }
    fn test_fs_op(_op: FsOp) -> Result<String, String> {
        unimplemented!();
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
