//! Compiles `tests/c/flow.c` against `include/push_sdk.h`, links it to the shared library
//! cargo built for these tests, and runs it against the SDK's fake auth-svc and gateway:
//! a C app signs in with its own secret store, connects, sends, reads events by polling and
//! through a callback, and opens an encrypted database, checking the error codes on the
//! way.

use std::path::{Path, PathBuf};
use std::process::Command;

use push_sdk::testing::{AutoGateway, FakeAuth};

/// The shared library cargo built: the file the C program links (the import library on
/// MSVC, the shared library elsewhere) and the directory it is found in when it runs.
struct Library {
    link: PathBuf,
    dir: PathBuf,
}

/// Builds the shared library (cargo builds only the test program for unit tests),
/// with the profile these tests were built with, and asks cargo where it put it: the test's
/// own path says nothing reliable about where the artifacts are (build-dir layouts differ).
fn build_library() -> Library {
    let mut command = Command::new(env!("CARGO"));
    command.args([
        "build",
        "--locked",
        "--lib",
        "-p",
        "push-sdk-c",
        "--message-format=json-render-diagnostics",
    ]);
    if !cfg!(debug_assertions) {
        command.arg("--release");
    }
    leave_out_of_coverage(&mut command);
    let built = command
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("cargo runs");
    assert!(
        built.status.success(),
        "the shared library does not build:\n{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let filenames: Vec<PathBuf> = String::from_utf8_lossy(&built.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|message| {
            message["reason"] == "compiler-artifact"
                && message["target"]["name"] == "push_sdk_c"
                && message["target"]["kind"]
                    .as_array()
                    .is_some_and(|kinds| kinds.iter().any(|kind| kind == "cdylib"))
        })
        .flat_map(|message| {
            message["filenames"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|name| name.as_str().map(PathBuf::from))
                .collect::<Vec<_>>()
        })
        .collect();
    let named = |name: &str| {
        filenames
            .iter()
            .find(|file| file.file_name().is_some_and(|file| file == name))
            .cloned()
    };
    let shared = named(&format!(
        "{}push_sdk_c{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    ))
    .unwrap_or_else(|| panic!("cargo reports no shared library among {filenames:?}"));
    let link = if cfg!(target_env = "msvc") {
        named("push_sdk_c.dll.lib")
            .unwrap_or_else(|| panic!("cargo reports no import library among {filenames:?}"))
    } else {
        shared.clone()
    };
    Library {
        link,
        dir: shared.parent().unwrap().to_path_buf(),
    }
}

/// Builds the shared library without coverage counters while `cargo llvm-cov` measures. Its
/// functions have the same names as those in the unit test program, but other hashes.
/// `llvm-cov` keeps only one function of each name, so the counts of the unit tests got lost.
/// For the same reason this crate has no integration tests: cargo would build a measured
/// shared library for them.
/// The build has its own folder, because cargo would reuse the measured files.
fn leave_out_of_coverage(command: &mut Command) {
    if std::env::var_os("CARGO_LLVM_COV").is_some() {
        command
            .env_remove("RUSTC_WRAPPER")
            .arg("--target-dir")
            .arg(Path::new(env!("OUT_DIR")).join("push-sdk-c-library"));
    }
}

fn compile(scratch: &Path, library: &Library) -> PathBuf {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let target = env!("PUSH_SDK_C_TARGET");
    let compiler = cc::Build::new()
        .target(target)
        .host(target)
        .opt_level(0)
        .cargo_metadata(false)
        .cargo_warnings(false)
        .get_compiler();
    let source = crate_dir.join("tests").join("c").join("flow.c");
    let include = crate_dir.join("include");
    let program = scratch.join(if cfg!(windows) { "flow.exe" } else { "flow" });
    let mut command = compiler.to_command();
    if compiler.is_like_msvc() {
        command
            .arg("/nologo")
            .arg(format!("/I{}", include.display()))
            .arg(&source)
            .arg(format!("/Fo{}\\", scratch.display()))
            .arg(format!("/Fe{}", program.display()))
            .arg("/link")
            .arg(&library.link);
    } else {
        command
            .arg("-std=c99")
            .arg("-D_POSIX_C_SOURCE=200809L")
            .arg("-Wall")
            .arg(format!("-I{}", include.display()))
            .arg(&source)
            .arg("-o")
            .arg(&program)
            .arg(format!("-L{}", library.dir.display()))
            .arg("-lpush_sdk_c")
            .arg(format!("-Wl,-rpath,{}", library.dir.display()))
            .arg("-lpthread");
    }
    let compiled = command.output().expect("the C compiler runs");
    assert!(
        compiled.status.success(),
        "the C program does not compile:\n{}{}",
        String::from_utf8_lossy(&compiled.stdout),
        String::from_utf8_lossy(&compiled.stderr)
    );
    program
}

#[test]
fn a_c_program_signs_in_sends_and_reads_events() {
    let scratch = PathBuf::from(env!("OUT_DIR")).join("push-sdk-c-flow");
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).unwrap();
    let library = build_library();
    let program = compile(&scratch, &library);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let (auth, gateway) = runtime.block_on(async {
        let auth = FakeAuth::start().await;
        let gateway = AutoGateway::start(auth.identity.clone()).await;
        // The program reads the audit status and notices.
        gateway.audit_on();
        (auth, gateway)
    });
    // The program finds the shared library next to it (Windows) or by its rpath.
    let mut path = std::ffi::OsString::from(&library.dir);
    path.push(if cfg!(windows) { ";" } else { ":" });
    path.push(std::env::var_os("PATH").unwrap_or_default());
    // JSON in the program's config: forward slashes need no escaping.
    let scratch_arg = scratch.display().to_string().replace('\\', "/");
    let ran = Command::new(&program)
        .args([
            auth.url.as_str(),
            gateway.url.as_str(),
            scratch_arg.as_str(),
        ])
        .env("PATH", path)
        .output()
        .expect("the C program runs");
    let stdout = String::from_utf8_lossy(&ran.stdout);
    println!("{stdout}");
    assert!(
        ran.status.success() && stdout.contains("c flow: PASS"),
        "the C program failed:\n{stdout}{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    drop(runtime);
    let _ = std::fs::remove_dir_all(&scratch);
}
