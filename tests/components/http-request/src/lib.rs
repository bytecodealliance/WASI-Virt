use wasi::http::outgoing_handler;
use wasi::http::types::{ErrorCode, Fields, Method, OutgoingRequest, Scheme};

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
    fn test_fs_op(_op: FsOp) -> Result<String, String> {
        unimplemented!();
    }
    fn test_stdio() -> () {
        unimplemented!();
    }
    fn test_http_request(
        method: String,
        scheme: Option<String>,
        authority: String,
        path_with_query: String,
    ) -> bool {
        let method = match method.as_str() {
            "GET" => Method::Get,
            "HEAD" => Method::Head,
            "POST" => Method::Post,
            "PUT" => Method::Put,
            "DELETE" => Method::Delete,
            "CONNECT" => Method::Connect,
            "OPTIONS" => Method::Options,
            "TRACE" => Method::Trace,
            "PATCH" => Method::Patch,
            _ => Method::Other(method),
        };
        let scheme = scheme.map(|scheme| match scheme.as_str() {
            "http" => Scheme::Http,
            "https" => Scheme::Https,
            _ => Scheme::Other(scheme),
        });

        let request = OutgoingRequest::new(Fields::new());
        request.set_method(&method).unwrap();
        request.set_scheme(scheme.as_ref()).unwrap();
        request.set_authority(Some(&authority)).unwrap();
        request.set_path_with_query(Some(&path_with_query)).unwrap();
        matches!(
            outgoing_handler::handle(request, None),
            Err(ErrorCode::HttpRequestDenied)
        )
    }
}

export!(VirtTestComponent);
