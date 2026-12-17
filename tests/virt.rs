use std::collections::BTreeMap;
use std::fs;
use std::path::{self, Path, PathBuf};
use std::process::Command;

use anyhow::{anyhow, bail, Context, Result};
use heck::ToSnakeCase;
use log::debug;
use serde::Deserialize;
use wac_graph::{plug, types::Package, CompositionGraph, EncodeOptions};
use wasi_virt::WasiVirt;
use wasmparser::{Chunk, Parser, Payload};

use wasmtime::component::ResourceTable;
use wasmtime::{
    component::{Component, Linker},
    Cache, Config, Engine, Store, WasmBacktraceDetails,
};
use wasmtime_wasi::{DirPerms, FilePerms, WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};
use wasmtime_wasi_config::{WasiConfig, WasiConfigVariables};
use wasmtime_wasi_http::p2::bindings::http::types::ErrorCode;
use wasmtime_wasi_http::p2::body::HyperOutgoingBody;
use wasmtime_wasi_http::p2::types::{HostFutureIncomingResponse, OutgoingRequestConfig};
use wasmtime_wasi_http::p2::{HttpResult, WasiHttpCtxView, WasiHttpHooks, WasiHttpView};
use wasmtime_wasi_http::WasiHttpCtx;
use wit_component::{ComponentEncoder, DecodedWasm};
use wit_parser::WorldItem;

wasmtime::component::bindgen!({
    world: "virt-test",
    path: "wit/p2",
    imports: { default: async },
    exports: { default: async },
});

fn cmd(arg: &str) -> Result<()> {
    let mut cmd = if cfg!(target_os = "windows") {
        let mut cmd = Command::new("cmd");
        cmd.arg("/C");
        cmd
    } else {
        let mut cmd = Command::new("sh");
        cmd.arg("-c");
        cmd
    };
    let output = cmd.arg(arg).output()?;
    if !output.status.success() {
        return Err(anyhow!(
            "failed running command: {}\n{}",
            arg,
            &String::from_utf8(output.stderr)?
        ));
    }
    Ok(())
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct TestExpectation {
    env: Option<Vec<(String, String)>>,
    config: Option<Vec<(String, String)>>,
    file_read: Option<String>,
    fs_ops: Option<TestExpectationFsOps>,
    encapsulation: Option<bool>,
    stdout: Option<String>,
    imports: Option<TestExpectationImports>,
    http_requests: Option<Vec<TestHttpRequest>>,
}

/// An outgoing HTTP request that the test component sends, and whether the virtualization should
/// allow it, passing it to the host, or refuse it.
#[derive(Deserialize, Debug)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct TestHttpRequest {
    method: String,
    scheme: Option<String>,
    authority: String,
    path_with_query: String,
    allowed: bool,
}

/// A request that reached the host.
#[derive(Debug)]
struct HostHttpRequest {
    method: String,
    uri: String,
    use_tls: bool,
}

/// Records the outgoing HTTP requests that reach the host, and refuses them, so that tests never
/// use the network.
#[derive(Default)]
struct RecordingHttpHooks {
    requests: Vec<HostHttpRequest>,
}

impl WasiHttpHooks for RecordingHttpHooks {
    fn send_request(
        &mut self,
        request: hyper::Request<HyperOutgoingBody>,
        config: OutgoingRequestConfig,
    ) -> HttpResult<HostFutureIncomingResponse> {
        self.requests.push(HostHttpRequest {
            method: request.method().to_string(),
            uri: request.uri().to_string(),
            use_tls: config.use_tls,
        });
        Err(ErrorCode::ConnectionRefused.into())
    }
}

/// Has the component apply `ops` to its filesystem, in order, and checks the result of each.
/// Then checks the host directory `host-dir`, so that a change is seen to reach the host and not
/// just the component's view of it.
#[derive(Deserialize, Debug)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct TestExpectationFsOps {
    /// A directory on the host, relative to the repository root and under `tests/generated/`.
    /// The harness creates it empty before the component runs.
    host_dir: Option<String>,
    ops: Vec<TestFsOp>,
    /// Files that must be in `host-dir` afterwards, by path relative to it, with their contents.
    #[serde(default)]
    host_files: BTreeMap<String, String>,
    /// Paths relative to `host-dir` that must not exist afterwards.
    #[serde(default)]
    host_absent: Vec<String>,
}

/// One filesystem operation; see `fs-op` in the `virt-test` world.
#[derive(Deserialize, Debug)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct TestFsOp {
    op: TestFsOpKind,
    path: String,
    /// The new path, for `rename`.
    to: Option<String>,
    /// The contents to write, for `write-file` and `append-file`; the expected contents, for a
    /// `read-file` that succeeds.
    contents: Option<String>,
    /// The new length, for `set-len`.
    len: Option<u64>,
    /// The kind of the I/O error that the operation must fail with, such as `NotFound`, as
    /// Rust's `std::io::ErrorKind` names it. The operation must succeed if this is not given.
    error: Option<String>,
}

#[derive(Deserialize, Debug, Clone, Copy)]
#[serde(rename_all = "kebab-case")]
enum TestFsOpKind {
    ReadFile,
    WriteFile,
    AppendFile,
    SetLen,
    CreateDir,
    RemoveDir,
    RemoveFile,
    Rename,
}

impl TestFsOp {
    fn to_fs_op(&self) -> Result<FsOp> {
        let path = self.path.clone();
        let contents = || {
            self.contents
                .clone()
                .with_context(|| format!("`{:?}` needs `contents`", self.op))
        };
        Ok(match self.op {
            TestFsOpKind::ReadFile => FsOp::ReadFile(path),
            TestFsOpKind::WriteFile => FsOp::WriteFile((path, contents()?)),
            TestFsOpKind::AppendFile => FsOp::AppendFile((path, contents()?)),
            TestFsOpKind::SetLen => {
                FsOp::SetLen((path, self.len.context("`set-len` needs `len`")?))
            }
            TestFsOpKind::CreateDir => FsOp::CreateDir(path),
            TestFsOpKind::RemoveDir => FsOp::RemoveDir(path),
            TestFsOpKind::RemoveFile => FsOp::RemoveFile(path),
            TestFsOpKind::Rename => {
                FsOp::Rename((path, self.to.clone().context("`rename` needs `to`")?))
            }
        })
    }
}

/// Checks that `path` is relative and made only of plain names, so that it cannot lead out of
/// the directory it is joined to.
fn plain_relative_path(path: &str) -> Result<&Path> {
    let path = Path::new(path);
    if path.as_os_str().is_empty()
        || !path
            .components()
            .all(|c| matches!(c, path::Component::Normal(_)))
    {
        bail!("{path:?} must be a relative path without `.` or `..`");
    }
    Ok(path)
}

/// Checks that `host_dir` is a directory that the harness may empty: one under `tests/generated`.
fn generated_host_dir(host_dir: &str) -> Result<PathBuf> {
    let path = plain_relative_path(host_dir)?;
    if !path.starts_with("tests/generated") || path == Path::new("tests/generated") {
        bail!("`host-dir` {host_dir:?} must be under tests/generated/");
    }
    Ok(path.to_path_buf())
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct TestExpectationImports {
    required: Option<Vec<String>>,
    disallowed: Option<Vec<String>>,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct TestCase {
    component: String,
    compose: Option<bool>,
    host_env: Option<BTreeMap<String, String>>,
    host_config: Option<BTreeMap<String, String>>,
    host_fs_path: Option<String>,
    /// What the host preopens as `/`. By default it is the repository root, read-only. With
    /// `host-fs-writable = true`, it is `tests/generated` instead, which git ignores, with full
    /// access: a test that writes can only write there.
    #[serde(default)]
    host_fs_writable: bool,
    /// Options for the virtualization, as the library takes them.
    virt_opts: Option<WasiVirt>,
    /// Arguments for the `wasi-virt` command, to build the virtualization with it instead of
    /// with the library from `virt-opts`. The harness adds `--out` and `--wasi-version`.
    virt_args: Option<Vec<String>>,
    expect: TestExpectation,
}

#[tokio::test]
async fn virt_test() -> Result<()> {
    let debug_enabled: bool = std::env::var("TEST_DEBUG").is_ok();
    if debug_enabled {
        env_logger::builder().is_test(true).try_init()?;
    }

    let wasi_adapter = fs::read("lib/wasi_snapshot_preview1.reactor.wasm")?;

    for test_case in fs::read_dir("tests/cases")? {
        let test_case = test_case?;
        let test_case_path = test_case.path();
        let test_case_file_name = test_case.file_name().to_string_lossy().to_string();
        let test_case_name = test_case_file_name.strip_suffix(".toml").unwrap();

        // Filtering...
        // if !test_case_name.starts_with("fs") {
        //     continue;
        // }

        println!("> {:?}", test_case_path);

        // load the test case JSON data
        let test: TestCase = toml::from_str(&fs::read_to_string(&test_case_path)?)
            .context(format!("Error reading test case {:?}", test_case_path))?;

        let component_name = &test.component;

        // build the generated test component
        let generated_path = PathBuf::from("tests/generated");
        fs::create_dir_all(&generated_path)?;

        debug!("- Building test component");

        let mut generated_component_path = generated_path.join(component_name);
        generated_component_path.set_extension("component.wasm");
        cmd(&format!(
            "cargo build -p {component_name} --target wasm32-wasip1 {}",
            if debug_enabled { "" } else { "--release" }
        ))?;

        debug!("- Encoding test component");

        // encode the component
        let component_core_path = &format!(
            "target/wasm32-wasip1/{}/{}.wasm",
            if debug_enabled { "debug" } else { "release" },
            component_name.to_snake_case()
        );
        let component_core = fs::read(component_core_path)?;
        let mut encoder = ComponentEncoder::default()
            .validate(true)
            .module(&component_core)?;
        encoder = encoder.adapter("wasi_snapshot_preview1", wasi_adapter.as_slice())?;
        fs::write(
            &generated_component_path,
            encoder.encode().with_context(|| "Encoding component")?,
        )?;

        // create the test case specific virtualization
        debug!("- Creating virtualization");

        let mut virt_component_path = generated_path.join(test_case_name);
        virt_component_path.set_extension("wasm");
        let virt_adapter = if let Some(virt_args) = &test.virt_args {
            if test.virt_opts.is_some() || test.compose.is_some() {
                bail!("`virt-args` cannot be combined with `virt-opts` or `compose` in [{test_case_path:?}]");
            }
            let output = Command::new(env!("CARGO_BIN_EXE_wasi-virt"))
                .args(virt_args)
                .arg("--wasi-version=0.2.12")
                .arg("--out")
                .arg(&virt_component_path)
                .output()?;
            if !output.status.success() {
                bail!(
                    "wasi-virt failed for [{test_case_path:?}]:\n{}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            fs::read(&virt_component_path)?
        } else {
            let mut virt_opts = test.virt_opts.clone().unwrap_or_default();
            virt_opts.exit(Default::default());
            if debug_enabled {
                virt_opts.debug(true);
                if test_case_name != "encapsulate" {
                    virt_opts.wasm_opt(false);
                }
            }
            if let Some(compose) = test.compose {
                if compose {
                    let compose_path = generated_component_path
                        .clone()
                        .into_os_string()
                        .into_string()
                        .unwrap();
                    virt_opts.compose_component_path(compose_path);
                    virt_opts.filter_imports()?;
                }
            }

            virt_opts.wasi_version(semver::Version::new(0, 2, 12));

            let virt_component = virt_opts.finish().with_context(|| {
                format!(
                    "Error creating virtual adapter {:?} for {:?}",
                    test_case_path, component_core_path
                )
            })?;

            fs::write(&virt_component_path, &virt_component.adapter)?;
            virt_component.adapter
        };

        // verify the encapsulation
        if test.expect.encapsulation.unwrap_or(false) {
            if let Some(impt) = has_component_import(virt_adapter.as_slice())? {
                panic!(
                    "Unexpected import \"{impt}\" in virtualization {:?}",
                    virt_component_path
                );
            }
        }

        let mut composed_path = generated_path.join(test_case_name);
        composed_path.set_extension("composed.wasm");
        let component_bytes = match test.compose {
            Some(true) => {
                // adapter is already composed
                virt_adapter
            }
            _ => {
                // compose the test component with the defined test virtualization
                debug!("- Composing virtualization");

                let mut graph = CompositionGraph::new();

                let virt_bytes = fs::read(&virt_component_path)?;
                let virt_pkg =
                    Package::from_bytes("wasi-virt", None, virt_bytes, graph.types_mut())
                        .context("failed to decode virtualized adapter package")?;
                let virt = graph.register_package(virt_pkg)?;

                let component_pkg = Package::from_file(
                    "component",
                    None,
                    &generated_component_path,
                    graph.types_mut(),
                )
                .context("failed to decode test component package")?;
                let component = graph.register_package(component_pkg)?;

                plug(&mut graph, vec![virt], component)
                    .context("failed to compose virtualization")?;

                let component_bytes = graph
                    .encode(EncodeOptions::default())
                    .context("failed to encode composed virtualization")?;

                fs::write(&composed_path, &component_bytes)?;

                component_bytes
            }
        };

        // execute the composed virtualized component test function
        debug!("- Executing composition");
        if let Some(host_dir) = test
            .expect
            .fs_ops
            .as_ref()
            .and_then(|e| e.host_dir.as_ref())
        {
            let host_dir = generated_host_dir(host_dir)?;
            match fs::remove_dir_all(&host_dir) {
                Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(err.into()),
                _ => {}
            }
            fs::create_dir_all(&host_dir)?;
        }
        let mut builder = WasiCtxBuilder::new();
        let _ = builder.inherit_stdio();
        if test.host_fs_writable {
            builder.preopened_dir(&generated_path, "/", DirPerms::all(), FilePerms::all())?;
        } else {
            builder.preopened_dir(".", "/", DirPerms::READ, FilePerms::READ)?;
        }
        if let Some(host_env) = &test.host_env {
            for (k, v) in host_env {
                builder.env(k, v);
            }
        }
        let wasi_config = {
            let mut config = WasiConfigVariables::new();
            if let Some(host_config) = &test.host_config {
                for (k, v) in host_config {
                    config.insert(k, v);
                }
            }
            config
        };
        let table = ResourceTable::new();
        let wasi = builder.build();

        let mut config = Config::new();
        config.cache(Some(Cache::from_file(None).unwrap()));
        config.wasm_backtrace_details(WasmBacktraceDetails::Enable);
        config.wasm_component_model(true);

        let engine = Engine::new(&config)?;
        let mut linker = Linker::new(&engine);

        let component = Component::from_binary(&engine, &component_bytes).unwrap();

        struct CommandCtx {
            table: ResourceTable,
            wasi: WasiCtx,
            wasi_config: WasiConfigVariables,
            wasi_http: WasiHttpCtx,
            http_hooks: RecordingHttpHooks,
        }
        impl WasiView for CommandCtx {
            fn ctx(&mut self) -> WasiCtxView<'_> {
                WasiCtxView {
                    ctx: &mut self.wasi,
                    table: &mut self.table,
                }
            }
        }
        impl WasiHttpView for CommandCtx {
            fn http(&mut self) -> WasiHttpCtxView<'_> {
                WasiHttpCtxView {
                    ctx: &mut self.wasi_http,
                    table: &mut self.table,
                    hooks: &mut self.http_hooks,
                }
            }
        }
        impl CommandCtx {
            fn wasi_config(&mut self) -> &mut WasiConfigVariables {
                &mut self.wasi_config
            }
        }

        wasmtime_wasi::p2::add_to_linker_async(&mut linker)?;
        wasmtime_wasi_http::p2::add_only_http_to_linker_async(&mut linker)?;
        wasmtime_wasi_config::add_to_linker(&mut linker, |ctx: &mut CommandCtx| {
            WasiConfig::new(ctx.wasi_config())
        })?;
        let mut store = Store::new(
            &engine,
            CommandCtx {
                table,
                wasi,
                wasi_config,
                wasi_http: WasiHttpCtx::new(),
                http_hooks: RecordingHttpHooks::default(),
            },
        );

        let instance = VirtTest::instantiate_async(&mut store, &component, &linker).await?;

        debug!("- Checking expectations");

        // env var expectation check
        if let Some(expect_env) = &test.expect.env {
            let env_vars = instance.call_test_get_env(&mut store).await?;
            if !env_vars.eq(expect_env) {
                return Err(anyhow!(
                    "Unexpected env vars testing {:?}:

    \x1b[1mExpected:\x1b[0m {:?}
    \x1b[1mActual:\x1b[0m {:?}

    {:?}",
                    test_case_path,
                    expect_env,
                    env_vars,
                    test
                ));
            }
        }

        // config property expectation check
        if let Some(expect_config) = &test.expect.config {
            let config_props = instance.call_test_get_config(&mut store).await?;
            if !config_props.eq(expect_config) {
                return Err(anyhow!(
                    "Unexpected config properties testing {:?}:

    \x1b[1mExpected:\x1b[0m {:?}
    \x1b[1mActual:\x1b[0m {:?}

    {:?}",
                    test_case_path,
                    expect_config,
                    config_props,
                    test
                ));
            }
        }

        // fs read expectation check
        if let Some(expect_file_read) = &test.expect.file_read {
            let file_read = instance
                .call_test_file_read(&mut store, test.host_fs_path.as_ref().unwrap())
                .await?;
            if file_read.starts_with("ERR") {
                debug!("> {}", file_read);
            }
            if !file_read.eq(expect_file_read) {
                debug!("expected: {expect_file_read}\n");
                debug!("got: {file_read}\n");
                bail!("Unexpected file read result testing [{test_case_path:?}]",);
            }
        }

        // fs operations expectation check
        if let Some(expect_fs_ops) = &test.expect.fs_ops {
            for (idx, op) in expect_fs_ops.ops.iter().enumerate() {
                let result = instance
                    .call_test_fs_op(&mut store, &op.to_fs_op()?)
                    .await?;
                debug!("> fs op {idx} {op:?}: {result:?}");
                match (&result, &op.error) {
                    (Ok(output), None) => {
                        if let (TestFsOpKind::ReadFile, Some(contents)) = (op.op, &op.contents) {
                            if output != contents {
                                bail!("Unexpected contents from fs op {idx} {op:?}: {output:?}, testing [{test_case_path:?}]");
                            }
                        }
                    }
                    (Err(kind), Some(expected)) if kind == expected => {}
                    _ => bail!(
                        "Unexpected result from fs op {idx} {op:?}: {result:?}, testing [{test_case_path:?}]"
                    ),
                }
            }
            let host_files = &expect_fs_ops.host_files;
            let host_absent = &expect_fs_ops.host_absent;
            if !host_files.is_empty() || !host_absent.is_empty() {
                let host_dir = generated_host_dir(expect_fs_ops.host_dir.as_deref().with_context(|| {
                    format!("`host-files` and `host-absent` need `host-dir` in [{test_case_path:?}]")
                })?)?;
                for (path, contents) in host_files {
                    let host_path = host_dir.join(plain_relative_path(path)?);
                    let written = fs::read_to_string(&host_path).with_context(|| {
                        format!("Reading {host_path:?} testing [{test_case_path:?}]")
                    })?;
                    if &written != contents {
                        bail!("Unexpected contents in {host_path:?}: {written:?}, testing [{test_case_path:?}]");
                    }
                }
                for path in host_absent {
                    let host_path = host_dir.join(plain_relative_path(path)?);
                    if fs::symlink_metadata(&host_path).is_ok() {
                        bail!("{host_path:?} should not exist, testing [{test_case_path:?}]");
                    }
                }
            }
        }

        if let Some(_expect_stdout) = &test.expect.stdout {
            // todo: expectation pending wasmtime stream flushing
            instance.call_test_stdio(&mut store).await?;
        }

        // HTTP request expectation check: an allowed request must reach the host unchanged, over
        // HTTPS, and a refused one must fail with `HTTP-request-denied` without reaching it
        if let Some(expect_http_requests) = &test.expect.http_requests {
            for expected in expect_http_requests {
                let host_requests_before = store.data().http_hooks.requests.len();
                let denied = instance
                    .call_test_http_request(
                        &mut store,
                        &expected.method,
                        expected.scheme.as_deref(),
                        &expected.authority,
                        &expected.path_with_query,
                    )
                    .await?;
                let host_requests = &store.data().http_hooks.requests[host_requests_before..];
                let as_expected = if expected.allowed {
                    let uri = format!("https://{}{}", expected.authority, expected.path_with_query);
                    !denied
                        && matches!(host_requests, [request]
                            if request.method == expected.method
                                && request.uri == uri
                                && request.use_tls)
                } else {
                    denied && host_requests.is_empty()
                };
                if !as_expected {
                    bail!(
                        "Unexpected outcome for HTTP request {expected:?} testing {test_case_path:?}: \
                         denied: {denied}, requests that reached the host: {host_requests:?}"
                    );
                }
            }
        }

        if let Some(expect_imports) = &test.expect.imports {
            let component_imports = collect_component_imports(component_bytes)?;

            if let Some(required_imports) = &expect_imports.required {
                for required_import in required_imports {
                    if !component_imports
                        .iter()
                        .any(|i| i.starts_with(required_import))
                    {
                        return Err(anyhow!(
                            "Required import missing {required_import} {:?}",
                            test_case_path
                        ));
                    }
                }
            }
            if let Some(disallowed_imports) = &expect_imports.disallowed {
                for disallowed_import in disallowed_imports {
                    if component_imports
                        .iter()
                        .any(|i| i.starts_with(disallowed_import))
                    {
                        return Err(anyhow!(
                            "Disallowed import {disallowed_import} {:?}",
                            test_case_path
                        ));
                    }
                }
            }
        }

        println!("\x1b[1;32m√\x1b[0m {:?}", test_case_path);
    }
    Ok(())
}

fn has_component_import(bytes: &[u8]) -> Result<Option<String>> {
    let mut parser = Parser::new(0);
    let mut offset = 0;
    loop {
        let payload = match parser.parse(&bytes[offset..], true)? {
            Chunk::NeedMoreData(_) => unreachable!(),
            Chunk::Parsed { payload, consumed } => {
                offset += consumed;
                payload
            }
        };
        match payload {
            Payload::ModuleSection {
                mut parser,
                unchecked_range: range,
            } => {
                let mut ioffset = range.start;
                loop {
                    let payload = match parser.parse(&bytes[ioffset..], true)? {
                        Chunk::NeedMoreData(_) => unreachable!(),
                        Chunk::Parsed { payload, consumed } => {
                            ioffset += consumed;
                            payload
                        }
                    };
                    match payload {
                        Payload::ImportSection(impt_section_reader) => {
                            for impt in impt_section_reader {
                                let impt = impt?;
                                if !impt.module.starts_with("[export]") {
                                    return Ok(Some(format!("{}#{}", impt.module, impt.name)));
                                }
                            }
                        }
                        Payload::End(_) => return Ok(None),
                        _ => {}
                    }
                }
            }
            Payload::End(_) => return Ok(None),
            _ => {}
        }
    }
}

fn collect_component_imports(component_bytes: Vec<u8>) -> Result<Vec<String>> {
    let (resolve, world_id) = match wit_component::decode(&component_bytes)? {
        DecodedWasm::WitPackage(..) => {
            bail!("expected a component, found a WIT package")
        }
        DecodedWasm::Component(resolve, world_id) => (resolve, world_id),
    };

    let mut import_ids: Vec<String> = vec![];
    for (_, import) in &resolve.worlds[world_id].imports {
        if let WorldItem::Interface { id, .. } = import {
            if let Some(id) = resolve.id_of(*id) {
                import_ids.push(id);
            }
        }
    }

    Ok(import_ids)
}
