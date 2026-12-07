// The build's branding (name, accent, logo, default theme), checked here and
// embedded; see `src/branding_build.rs`.
#[path = "src/branding_build.rs"]
mod branding_build;
// The commit the build was made from; see `src/build_commit.rs`.
#[path = "src/build_commit.rs"]
mod build_commit;

fn main() {
    // cargo test binaries don't receive tauri-build's application manifest
    // (it rides RT_MANIFEST on app binaries only), so on windows-msvc the
    // loader binds WinSxS comctl32 5.82 and the exe dies at load with
    // STATUS_ENTRYPOINT_NOT_FOUND — tauri's windowing imports need
    // Common-Controls 6. Merge the v6 dependency into test targets too.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!(
            "cargo:rustc-link-arg-tests=/MANIFESTDEPENDENCY:type='win32' \
       name='Microsoft.Windows.Common-Controls' version='6.0.0.0' \
       processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'"
        );
    }
    branding();
    commit_stamp();
    tauri_build::build()
}

/// `CHAPPA_BUILD_COMMIT`: the short hash of the checkout's `HEAD`, with
/// `-dirty` when it had changes, or `unknown` outside a git checkout. The
/// build script reruns when `HEAD`, the branch it names or the index moves;
/// an edit that is never staged does not rerun it, so `-dirty` can lag until
/// the next rerun.
fn commit_stamp() {
    let manifest = std::path::PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"),
    );
    let rev = build_commit::git(&manifest, &["rev-parse", "--short=12", "HEAD"]);
    let status = rev
        .as_ref()
        .and_then(|_| build_commit::git(&manifest, &["status", "--porcelain"]));
    let stamp = build_commit::stamp(rev.as_deref(), status.as_deref());
    println!("cargo:rustc-env=CHAPPA_BUILD_COMMIT={stamp}");

    let git_dir = build_commit::git(&manifest, &["rev-parse", "--git-dir"]);
    let common_dir = build_commit::git(&manifest, &["rev-parse", "--git-common-dir"]);
    if let (Some(git_dir), Some(common_dir)) = (git_dir, common_dir) {
        let git_dir = build_commit::git_path(&manifest, &git_dir);
        let common_dir = build_commit::git_path(&manifest, &common_dir);
        let head_ref = build_commit::git(&manifest, &["symbolic-ref", "-q", "HEAD"]);
        for file in build_commit::watched_files(&git_dir, &common_dir, head_ref.as_deref()) {
            println!("cargo:rerun-if-changed={}", file.display());
        }
    }
}

/// `CHAPPA_BRANDING` names the build's branding file (relative paths from
/// this crate's folder). Unset = the app's own identity. A file that does
/// not check out fails the build: a branded build must never ship half its
/// branding or a logo that was not cleaned.
fn branding() {
    println!("cargo:rerun-if-env-changed=CHAPPA_BRANDING");
    let manifest = std::path::PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"),
    );
    let branding = match std::env::var_os("CHAPPA_BRANDING").filter(|v| !v.is_empty()) {
        None => branding_build::Branding::default(),
        Some(file) => {
            let loaded = branding_build::load(&manifest.join(file))
                .unwrap_or_else(|e| panic!("branding: {e}"));
            for file in &loaded.files {
                println!("cargo:rerun-if-changed={}", file.display());
            }
            for warning in &loaded.warnings {
                println!("cargo:warning={warning}");
            }
            loaded.branding
        }
    };
    let out =
        std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR")).join("branding.rs");
    std::fs::write(out, branding_build::render(&branding)).expect("write the branding constants");
}
