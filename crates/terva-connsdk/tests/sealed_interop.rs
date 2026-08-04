//! Cross-language proof for SealedState: the `testdata/go-interop/` tree was
//! sealed by the REAL Go `connsdk.SealedState` (terva @ `246f23d3`, via a
//! scratch `go run` harness), and this suite opens it with the Rust port —
//! key-file parse, base64, age decrypt, bound-value parse, binding check,
//! all against artifacts the host actually produces.
//!
//! The reverse direction (Rust seals, Go loads) is covered by
//! `seal_a_tree_for_the_go_loader` below: run it with `INTEROP_SEAL_HOME`
//! set, then point the Go harness's `load` mode at that home. Verified by
//! hand when this fixture was minted; the harness lives in the session
//! notes, not this repo, because it needs the terva checkout.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use terva_connsdk::SealedState;

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/testdata/go-interop")
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &dest);
        } else {
            fs::copy(entry.path(), &dest).unwrap();
        }
    }
}

#[test]
fn opens_a_tree_the_go_sdk_sealed() {
    let _guard = ENV_LOCK.lock().unwrap();
    let home = std::env::temp_dir().join(format!("terva-go-interop-{}", std::process::id()));
    let _ = fs::remove_dir_all(&home);
    copy_tree(&fixture(), &home);
    std::env::set_var("TERVA_HOME", &home);

    let state = SealedState::new("matrix", ["/access_token", "/nested/refresh"]);
    state.clean().expect("the Go-sealed tree must verify clean");

    let doc = state.load().expect("open the Go-sealed tree");
    let v: serde_json::Value = serde_json::from_slice(&doc).unwrap();
    assert_eq!(v["access_token"], "syt_go_sealed_me");
    assert_eq!(v["nested"]["refresh"], "r_go_2");
    assert_eq!(v["homeserver"], "https://matrix.example");
    assert_eq!(
        v["poll_offset"].as_i64(),
        Some(9007199254740993),
        "2^53+1 must survive both languages' round trips"
    );

    // A Rust save of the still-sealed on-disk doc must leave the Go-sealed
    // ciphertext byte-identical (seal skips values already carrying the
    // prefix — churn would quietly re-bind a moved value). A save of the
    // OPENED doc re-seals with fresh randomness, so the file stays clean
    // either way; byte-stability is only promised for sealed input.
    let sealed_on_disk = fs::read(state.path()).unwrap();
    let before: serde_json::Value = serde_json::from_slice(&sealed_on_disk).unwrap();
    state.save(&sealed_on_disk).expect("re-save the sealed doc");
    state.clean().expect("re-saved tree must still be clean");
    let after: serde_json::Value =
        serde_json::from_slice(&fs::read(state.path()).unwrap()).unwrap();
    assert_eq!(
        before["access_token"], after["access_token"],
        "re-sealing must not churn a value the Go side sealed"
    );
    // And the re-sealed tree still opens.
    let v: serde_json::Value = serde_json::from_slice(&state.load().unwrap()).unwrap();
    assert_eq!(v["access_token"], "syt_go_sealed_me");

    std::env::remove_var("TERVA_HOME");
    let _ = fs::remove_dir_all(&home);
}

/// Seeds a tree for the Go harness's `load` mode: seals with the RUST port,
/// for Go to open. Ignored in normal runs — it exists to be pointed at a
/// scratch home when re-verifying interop after a change on either side:
///
/// ```sh
/// INTEROP_SEAL_HOME=/tmp/rust-sealed cargo test -p terva-connsdk \
///     --test sealed_interop -- --ignored
/// go run <harness> load /tmp/rust-sealed
/// ```
#[test]
#[ignore = "manual reverse-interop seeder; needs INTEROP_SEAL_HOME and the Go harness"]
fn seal_a_tree_for_the_go_loader() {
    let _guard = ENV_LOCK.lock().unwrap();
    let home = PathBuf::from(
        std::env::var("INTEROP_SEAL_HOME").expect("set INTEROP_SEAL_HOME to a scratch dir"),
    );
    fs::create_dir_all(&home).unwrap();
    std::env::set_var("TERVA_HOME", &home);

    // Reuse the fixture's terva recipient so its terva-identity.txt still
    // opens what we seal here.
    fs::copy(fixture().join("config.json"), home.join("config.json")).unwrap();
    fs::copy(
        fixture().join("terva-identity.txt"),
        home.join("terva-identity.txt"),
    )
    .unwrap();

    let state = SealedState::new("matrix", ["/access_token", "/nested/refresh"]);
    state
        .save(
            br#"{"access_token":"syt_rust_sealed_me","homeserver":"https://matrix.example","nested":{"refresh":"r_rust_2"},"poll_offset":9007199254740993}"#,
        )
        .unwrap();
    state.clean().unwrap();
    std::env::remove_var("TERVA_HOME");
    eprintln!("rust-sealed tree ready at {}", home.display());
}
