use std::env;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Read the `edition` key from a crate manifest so payload compilation can
/// never drift from the manifests on an edition bump (the previous hardcoded
/// `--edition=2024` in two places silently kept payloads on the old edition).
fn manifest_edition(manifest: &Path) -> String {
    let text = std::fs::read_to_string(manifest)
        .unwrap_or_else(|_| panic!("failed to read {}", manifest.display()));
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("edition")
            && let Some((_, value)) = rest.split_once('=')
        {
            let value = value.trim().trim_matches('"');
            if !value.is_empty() {
                return value.to_string();
            }
        }
    }
    panic!("no edition key found in {}", manifest.display());
}

/// Compile one static user payload from the shared rustix-init source with the
/// given variant cfgs, linking the prebuilt rustix-user runtime.
///
/// Flag divergence from `.cargo/config.toml` is deliberate: the kernel uses
/// `code-model=kernel` + `no-redzone`, while these are freestanding Ring-3
/// payloads linked at fixed low addresses (`code-model=small` is correct
/// there). No red-zone handling is needed because payloads execute with
/// maskable interrupts disabled and the syscall entry swaps to a per-task
/// kernel stack, so nothing asynchronously consumes a user red zone.
#[allow(clippy::too_many_arguments)]
fn build_payload(
    rustc: &OsStr,
    root: &Path,
    out_dir: &Path,
    externs: &[(&str, &Path)],
    source: &Path,
    linker_script: &Path,
    crate_name: &str,
    output: &Path,
    cfgs: &[&str],
    edition: &str,
) {
    build_payload_with_flags(
        rustc,
        root,
        out_dir,
        externs,
        source,
        linker_script,
        crate_name,
        output,
        cfgs,
        edition,
        &[],
    );
}

#[allow(clippy::too_many_arguments)]
fn build_payload_with_flags(
    rustc: &OsStr,
    root: &Path,
    out_dir: &Path,
    externs: &[(&str, &Path)],
    source: &Path,
    linker_script: &Path,
    crate_name: &str,
    output: &Path,
    cfgs: &[&str],
    edition: &str,
    extra_flags: &[&str],
) {
    let mut command = Command::new(rustc);
    command
        .current_dir(root)
        .env("OUT_DIR", out_dir)
        .arg("--crate-name")
        .arg(crate_name)
        .arg(format!("--edition={edition}"))
        .arg("--check-cfg=cfg(rustix_fault_probe)")
        .arg("--check-cfg=cfg(rustix_child_probe)")
        .arg("--check-cfg=cfg(rustix_spawner_probe)")
        .arg("--check-cfg=cfg(rustix_exec_probe)")
        .arg("--check-cfg=cfg(rustix_exec_target_probe)")
        .arg("--check-cfg=cfg(rustix_user_fault_ud)")
        .arg("--check-cfg=cfg(rustix_user_fault_page)")
        .arg("--check-cfg=cfg(rustix_user_fault_gp)")
        .arg("--check-cfg=cfg(rustix_user_fault_de)")
        .arg("--check-cfg=cfg(rustix_invalid_syscall_return_probe)")
        .arg("--check-cfg=cfg(rustix_fd0_probe)")
        .arg("--check-cfg=cfg(rustix_hello_exec_probe)")
        .arg("--check-cfg=cfg(rustix_hello_sudo_probe)")
        .arg("--check-cfg=cfg(rustix_account_sudo_probe)")
        .arg("--check-cfg=cfg(rustix_login_probe)")
        .arg("--check-cfg=cfg(rustix_rustz_probe)")
        .arg("--crate-type=bin")
        .arg("--target=x86_64-unknown-none")
        .arg("-Cpanic=abort")
        .arg("-Copt-level=2")
        .arg("-Cdebuginfo=0")
        .arg("-Ccode-model=small")
        .arg("-Crelocation-model=static")
        .arg("-Ctarget-feature=-avx,-avx2,-avx512f")
        .arg(format!("-Clink-arg=-T{}", linker_script.display()))
        .arg("-Clink-arg=--build-id=none")
        .arg("-Clink-arg=--strip-debug")
        // Payload rlibs (rustix-user, librustix) live beside the outputs, so
        // transitive `--extern` dependencies resolve without search paths in
        // the source.
        .arg(format!("-Ldependency={}", out_dir.display()));
    for (name, path) in externs {
        command
            .arg("--extern")
            .arg(format!("{name}={}", path.display()));
    }
    command.arg(source).arg("-o").arg(output);
    for cfg in cfgs {
        command.arg(format!("--cfg={cfg}"));
    }
    for flag in extra_flags {
        command.arg(flag);
    }
    let status = command
        .status()
        .unwrap_or_else(|_| panic!("failed to invoke rustc for {crate_name}"));
    assert!(status.success(), "failed to build {crate_name} ELF");
}

/// Compile one payload-support rlib with the shared freestanding flags.
#[allow(clippy::too_many_arguments)]
fn build_rlib(
    rustc: &std::ffi::OsStr,
    root: &Path,
    crate_name: &str,
    edition: &str,
    source: &Path,
    out_dir: &Path,
    externs: &[(&str, &Path)],
    what: &str,
) {
    build_rlib_with_flags(
        rustc,
        root,
        crate_name,
        edition,
        source,
        out_dir,
        externs,
        what,
        &[],
    );
}

#[allow(clippy::too_many_arguments)]
fn build_rlib_with_flags(
    rustc: &std::ffi::OsStr,
    root: &Path,
    crate_name: &str,
    edition: &str,
    source: &Path,
    out_dir: &Path,
    externs: &[(&str, &Path)],
    what: &str,
    extra_flags: &[&str],
) {
    let mut command = Command::new(rustc);
    command
        .current_dir(root)
        .arg("--crate-name")
        .arg(crate_name)
        .arg(format!("--edition={edition}"))
        .arg("--crate-type=rlib")
        .arg("--target=x86_64-unknown-none")
        .arg("-Cpanic=abort")
        .arg("-Copt-level=2")
        .arg("-Cdebuginfo=0")
        .arg("-Ccode-model=small")
        .arg("-Crelocation-model=static")
        .arg("-Ctarget-feature=-avx,-avx2,-avx512f");
    for (name, path) in externs {
        command
            .arg("--extern")
            .arg(format!("{name}={}", path.display()));
    }
    for flag in extra_flags {
        command.arg(flag);
    }
    let status = command
        .arg(source)
        .arg("--out-dir")
        .arg(out_dir)
        .status()
        .expect("failed to invoke rustc");
    assert!(status.success(), "failed to build {what}");
}

fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest directory"));
    let source = root.join("crates/rustix-init/src/main.rs");
    let linker_script = root.join("crates/rustix-init/linker.ld");
    let runtime_source = root.join("crates/rustix-user/src/lib.rs");
    let runtime_manifest = root.join("crates/rustix-user/Cargo.toml");
    let sdk_source = root.join("crates/librustix/src/lib.rs");
    let sdk_manifest = root.join("crates/librustix/Cargo.toml");
    let hello_source = root.join("crates/rustix-hello/src/main.rs");
    let hello_manifest = root.join("crates/rustix-hello/Cargo.toml");
    let hello_linker_script = root.join("crates/rustix-hello/linker.ld");
    let login_source = root.join("crates/rustix-login/src/main.rs");
    let login_manifest = root.join("crates/rustix-login/Cargo.toml");
    let login_linker_script = root.join("crates/rustix-login/linker.ld");
    let userctl_source = root.join("crates/rustix-userctl/src/main.rs");
    let userctl_manifest = root.join("crates/rustix-userctl/Cargo.toml");
    let userctl_linker_script = root.join("crates/rustix-userctl/linker.ld");
    let crabshell_source = root.join("crates/crabshell/src/lib.rs");
    let crabshell_manifest = root.join("crates/crabshell/Cargo.toml");
    let shell_source = root.join("crates/rustix-shell/src/main.rs");
    let shell_manifest = root.join("crates/rustix-shell/Cargo.toml");
    let shell_linker_script = root.join("crates/rustix-shell/linker.ld");
    println!("cargo:rerun-if-changed={}", source.display());
    println!("cargo:rerun-if-changed={}", linker_script.display());
    println!("cargo:rerun-if-changed={}", runtime_source.display());
    println!("cargo:rerun-if-changed={}", runtime_manifest.display());
    println!("cargo:rerun-if-changed={}", sdk_source.display());
    println!("cargo:rerun-if-changed={}", sdk_manifest.display());
    println!("cargo:rerun-if-changed={}", hello_source.display());
    println!("cargo:rerun-if-changed={}", hello_manifest.display());
    println!("cargo:rerun-if-changed={}", hello_linker_script.display());
    println!("cargo:rerun-if-changed={}", login_source.display());
    println!("cargo:rerun-if-changed={}", login_manifest.display());
    println!("cargo:rerun-if-changed={}", login_linker_script.display());
    println!("cargo:rerun-if-changed={}", userctl_source.display());
    println!("cargo:rerun-if-changed={}", userctl_manifest.display());
    println!("cargo:rerun-if-changed={}", userctl_linker_script.display());
    println!("cargo:rerun-if-changed={}", shell_source.display());
    println!("cargo:rerun-if-changed={}", shell_manifest.display());
    println!("cargo:rerun-if-changed={}", shell_linker_script.display());
    // Command utilities (Milestone 6b): each is a standalone librustix app
    // built by the payload loop below and installed by init into /usr/bin.
    const UTILITY_CRATES: [(&str, &str); 38] = [
        ("rustix_cat", "rustix-cat"),
        ("rustix_ls", "rustix-ls"),
        ("rustix_mkdir", "rustix-mkdir"),
        ("rustix_touch", "rustix-touch"),
        ("rustix_cp", "rustix-cp"),
        ("rustix_mv", "rustix-mv"),
        ("rustix_rm", "rustix-rm"),
        ("rustix_rmdir", "rustix-rmdir"),
        ("rustix_echo", "rustix-echo"),
        ("rustix_shutdown", "rustix-shutdown"),
        ("rustix_reboot", "rustix-reboot"),
        ("rustix_sudo", "rustix-sudo"),
        ("rustix_editt", "rustix-editt"),
        ("rustix_head", "rustix-head"),
        ("rustix_tail", "rustix-tail"),
        ("rustix_wc", "rustix-wc"),
        ("rustix_grep", "rustix-grep"),
        ("rustix_find", "rustix-find"),
        ("rustix_du", "rustix-du"),
        ("rustix_stat", "rustix-stat"),
        ("rustix_chmod", "rustix-chmod"),
        ("rustix_cksum", "rustix-cksum"),
        ("rustix_sha256sum", "rustix-sha256sum"),
        ("rustix_base64", "rustix-base64"),
        ("rustix_env", "rustix-env"),
        ("rustix_printenv", "rustix-printenv"),
        ("rustix_whoami", "rustix-whoami"),
        ("rustix_id", "rustix-id"),
        ("rustix_date", "rustix-date"),
        ("rustix_uname", "rustix-uname"),
        ("rustix_ps", "rustix-ps"),
        ("rustix_kill", "rustix-kill"),
        ("rustix_test", "rustix-test"),
        ("rustix_sleep", "rustix-sleep"),
        ("rustix_true", "rustix-true"),
        ("rustix_false", "rustix-false"),
        ("rustix_pwd", "rustix-pwd"),
        ("rustix_diskutil", "rustix-diskutil"),
    ];
    for (_, dir) in UTILITY_CRATES {
        for file in ["src/main.rs", "Cargo.toml", "linker.ld"] {
            println!(
                "cargo:rerun-if-changed={}",
                root.join("crates").join(dir).join(file).display()
            );
        }
    }
    println!("cargo:rerun-if-changed={}", crabshell_source.display());
    println!("cargo:rerun-if-changed={}", crabshell_manifest.display());
    println!(
        "cargo:rerun-if-changed={}",
        root.join("crates/rustz/src").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        root.join("crates/rustz/linker.ld").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        root.join("crates/rustz/samples").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        root.join("crates/rustz/samples/ring3.rs").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        root.join("crates/rustz/samples/bounds.rs").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        root.join("crates/rustz/src/lib.rs").display()
    );
    println!("cargo:rerun-if-env-changed=RUSTC");
    println!("cargo:rerun-if-env-changed=RUSTFLAGS");
    // The fault-probe feature selection below branches on these env vars;
    // without explicit triggers Cargo could reuse payloads built for a
    // different probe configuration.
    for feature_env in [
        "CARGO_FEATURE_PROBE_USER_FAULT",
        "CARGO_FEATURE_PROBE_USER_PAGE_FAULT",
        "CARGO_FEATURE_PROBE_USER_GENERAL_PROTECTION",
        "CARGO_FEATURE_PROBE_USER_DIVIDE_ERROR",
        "CARGO_FEATURE_PROBE_USER_INVALID_SYSCALL_RETURN",
        "CARGO_FEATURE_PROBE_FD0_INPUT",
        "CARGO_FEATURE_PROBE_LOGIN",
        "CARGO_FEATURE_PROBE_ACCOUNT_SUDO",
        "CARGO_FEATURE_PROBE_RUSTZ",
    ] {
        println!("cargo:rerun-if-env-changed={feature_env}");
    }

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("none") {
        return;
    }

    // rustix-init has no manifest of its own; it shares the rustix-user
    // crate's edition by construction (same source tree, compiled together).
    let edition = manifest_edition(&runtime_manifest);

    let rustc = env::var_os("RUSTC").expect("Cargo provides RUSTC");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo provides OUT_DIR"));

    // Rustz samples: compiled by the in-repo `rustz` compiler (a build
    // dependency of the kernel) rather than by rustc. The opt-in `probe-rustz`
    // init embeds and spawns them in Ring 3: `ring3.rs` checks the language
    // subset and exits 42; `bounds.rs` exercises the runtime array bounds
    // check and traps with #UD (status 134).
    // The kernel build compiles the rustz samples with the in-repo `rustz`
    // compiler (a build dependency). External `mod name;` files are resolved
    // against the samples directory.
    let samples_dir = root.join("crates/rustz/samples");
    let samples_dir_text = samples_dir
        .to_str()
        .expect("sample directory path is valid UTF-8");
    let compile_rustz_sample = |source_path: &str, output_name: &str| {
        let sample = root.join(source_path);
        let text = std::fs::read_to_string(&sample)
            .unwrap_or_else(|_| panic!("failed to read {}", sample.display()));
        let mut loaded_sources: Vec<(String, String)> = Vec::new();
        let image = {
            let mut loader = |path: &str, out: &mut Vec<u8>| -> Result<(), String> {
                let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
                out.extend_from_slice(&bytes);
                loaded_sources.push((
                    String::from(path),
                    String::from_utf8_lossy(&bytes).into_owned(),
                ));
                Ok(())
            };
            rustz::compile_with_loader(&text, samples_dir_text, &mut loader)
        }
        .unwrap_or_else(|error| {
            let file_id = error.span.map_or(0, |span| span.file);
            let rendered = if file_id == 0 {
                error.render(&sample.display().to_string(), &text)
            } else {
                match loaded_sources.get((file_id - 1) as usize) {
                    Some((path, loaded_text)) => error.render(path, loaded_text),
                    None => error.render(&sample.display().to_string(), &text),
                }
            };
            panic!("failed to compile rustz sample: {rendered}")
        });
        std::fs::write(out_dir.join(output_name), image)
            .unwrap_or_else(|_| panic!("failed to write {output_name}"));
    };
    compile_rustz_sample("crates/rustz/samples/ring3.rs", "rustz-hello.elf");
    compile_rustz_sample("crates/rustz/samples/bounds.rs", "rustz-bounds.elf");
    // The on-Rustix compiler reads these sources from RWFS at runtime, so copy
    // them verbatim into OUT_DIR for init to embed.
    std::fs::copy(
        root.join("crates/rustz/samples/on_rustix.rs"),
        out_dir.join("rustz-on-rustix.rs"),
    )
    .expect("failed to copy the on-Rustix rustz sample");
    std::fs::copy(
        root.join("crates/rustz/samples/helpers.rs"),
        out_dir.join("rustz-on-rustix-helpers.rs"),
    )
    .expect("failed to copy the on-Rustix rustz helpers module");
    let runtime = out_dir.join("librustix_user.rlib");
    build_rlib(
        &rustc,
        &root,
        "rustix_user",
        &edition,
        &runtime_source,
        &out_dir,
        &[],
        "rustix-user runtime",
    );

    // The Milestone 6 SDK rlib layers on rustix-user the same way standalone
    // applications consume it through Cargo; the sample payload below links
    // it through `--extern librustix`.
    let sdk_edition = manifest_edition(&sdk_manifest);
    let sdk = out_dir.join("liblibrustix.rlib");
    build_rlib(
        &rustc,
        &root,
        "librustix",
        &sdk_edition,
        &sdk_source,
        &out_dir,
        &[("rustix_user", &runtime)],
        "librustix SDK",
    );

    // The userspace shell links the Crabshell parser crate directly (the
    // kernel and the shell share one grammar implementation).
    let crabshell_edition = manifest_edition(&crabshell_manifest);
    let crabshell_rlib = out_dir.join("libcrabshell.rlib");
    build_rlib(
        &rustc,
        &root,
        "crabshell",
        &crabshell_edition,
        &crabshell_source,
        &out_dir,
        &[],
        "crabshell parser",
    );

    // The Rustix-targeted rustz binary links the compiler core directly. The
    // source is `no_std` + `alloc` (no `hosted` feature), so it compiles for
    // the freestanding target with the shared rlib flags. Size-optimize it
    // because the resulting `rustz.elf` is embedded in the probe init carrier
    // (the probe init must stay within the kernel's 512-page image/mapping
    // bounds).
    let rustz_edition = manifest_edition(&root.join("crates/rustz/Cargo.toml"));
    let rustz_rlib = out_dir.join("librustz.rlib");
    build_rlib_with_flags(
        &rustc,
        &root,
        "rustz",
        &rustz_edition,
        &root.join("crates/rustz/src/lib.rs"),
        &out_dir,
        &[],
        "rustz compiler core",
        &["-Copt-level=s"],
    );

    // Payload build order respects embedded-image dependencies: the exec
    // tester embeds the exec target, the spawner embeds the plain child, and
    // init embeds the child, spawner, and exec tester.
    build_payload(
        &rustc,
        &root,
        &out_dir,
        &[("rustix_user", &runtime)],
        &source,
        &linker_script,
        "rustix_child",
        &out_dir.join("rustix-child.elf"),
        &["rustix_child_probe"],
        &edition,
    );
    build_payload(
        &rustc,
        &root,
        &out_dir,
        &[("rustix_user", &runtime)],
        &source,
        &linker_script,
        "rustix_exec_target",
        &out_dir.join("rustix-exec-target.elf"),
        &["rustix_exec_target_probe"],
        &edition,
    );
    build_payload(
        &rustc,
        &root,
        &out_dir,
        &[("rustix_user", &runtime)],
        &source,
        &linker_script,
        "rustix_exec",
        &out_dir.join("rustix-exec.elf"),
        &["rustix_exec_probe"],
        &edition,
    );
    build_payload(
        &rustc,
        &root,
        &out_dir,
        &[("rustix_user", &runtime)],
        &source,
        &linker_script,
        "rustix_spawner",
        &out_dir.join("rustix-spawner.elf"),
        &["rustix_spawner_probe"],
        &edition,
    );
    build_payload(
        &rustc,
        &root,
        &out_dir,
        &[("rustix_user", &runtime)],
        &source,
        &linker_script,
        "rustix_pipe_probe",
        &out_dir.join("rustix-pipe-probe.elf"),
        &["rustix_pipe_probe"],
        &edition,
    );

    let fault_modes = [
        ("CARGO_FEATURE_PROBE_USER_FAULT", "rustix_user_fault_ud"),
        (
            "CARGO_FEATURE_PROBE_USER_PAGE_FAULT",
            "rustix_user_fault_page",
        ),
        (
            "CARGO_FEATURE_PROBE_USER_GENERAL_PROTECTION",
            "rustix_user_fault_gp",
        ),
        (
            "CARGO_FEATURE_PROBE_USER_DIVIDE_ERROR",
            "rustix_user_fault_de",
        ),
        (
            "CARGO_FEATURE_PROBE_USER_INVALID_SYSCALL_RETURN",
            "rustix_invalid_syscall_return_probe",
        ),
    ];
    let enabled_fault_modes: Vec<_> = fault_modes
        .iter()
        .filter(|(feature, _)| env::var_os(feature).is_some())
        .collect();
    assert!(
        enabled_fault_modes.len() <= 1,
        "only one user-fault probe feature may be enabled"
    );
    let mut init_cfgs: Vec<&str> = Vec::new();
    if let Some((_, mode)) = enabled_fault_modes.first() {
        init_cfgs.push("rustix_fault_probe");
        init_cfgs.push(mode);
    }
    if env::var_os("CARGO_FEATURE_PROBE_FD0_INPUT").is_some() {
        init_cfgs.push("rustix_fd0_probe");
    }
    if env::var_os("CARGO_FEATURE_PROBE_LOGIN").is_some() {
        init_cfgs.push("rustix_login_probe");
    }
    if env::var_os("CARGO_FEATURE_PROBE_ACCOUNT_SUDO").is_some() {
        init_cfgs.push("rustix_account_sudo_probe");
    }
    if env::var_os("CARGO_FEATURE_PROBE_RUSTZ").is_some() {
        init_cfgs.push("rustix_rustz_probe");
    }
    // Standalone SDK sample (Milestone 6 groundwork): built from the
    // `rustix-hello` crate source against the librustix rlib above, using the
    // crate's own linker script. The same source builds outside the kernel
    // with `just sdk-build`; init embeds this artifact and spawns it through
    // the normal spawn-from-memory launch path in the process smoke.
    let hello_edition = manifest_edition(&hello_manifest);
    build_payload(
        &rustc,
        &root,
        &out_dir,
        &[("rustix_user", &runtime), ("librustix", &sdk)],
        &hello_source,
        &hello_linker_script,
        "rustix_hello",
        &out_dir.join("rustix-hello.elf"),
        &[],
        &hello_edition,
    );
    // Execer variant of the same hello source: replaces itself with the
    // installed /usr/bin/rustix-hello via exec_path_argv (sdk-fs smoke).
    build_payload(
        &rustc,
        &root,
        &out_dir,
        &[("rustix_user", &runtime), ("librustix", &sdk)],
        &hello_source,
        &hello_linker_script,
        "rustix_hello_exec",
        &out_dir.join("rustix-hello-exec.elf"),
        &["rustix_hello_exec_probe"],
        &hello_edition,
    );
    build_payload(
        &rustc,
        &root,
        &out_dir,
        &[("rustix_user", &runtime), ("librustix", &sdk)],
        &hello_source,
        &hello_linker_script,
        "rustix_hello_sudo",
        &out_dir.join("rustix-hello-sudo.elf"),
        &["rustix_hello_sudo_probe"],
        &hello_edition,
    );
    let userctl_edition = manifest_edition(&userctl_manifest);
    build_payload(
        &rustc,
        &root,
        &out_dir,
        &[("rustix_user", &runtime), ("librustix", &sdk)],
        &userctl_source,
        &userctl_linker_script,
        "rustix_userctl",
        &out_dir.join("rustix-userctl.elf"),
        &[],
        &userctl_edition,
    );
    let shell_edition = manifest_edition(&shell_manifest);
    build_payload(
        &rustc,
        &root,
        &out_dir,
        &[
            ("rustix_user", &runtime),
            ("librustix", &sdk),
            ("crabshell", &crabshell_rlib),
        ],
        &shell_source,
        &shell_linker_script,
        "rustix_shell",
        &out_dir.join("rustix-shell.elf"),
        &[],
        &shell_edition,
    );
    let login_edition = manifest_edition(&login_manifest);
    build_payload(
        &rustc,
        &root,
        &out_dir,
        &[("rustix_user", &runtime), ("librustix", &sdk)],
        &login_source,
        &login_linker_script,
        "rustix_login",
        &out_dir.join("rustix-login.elf"),
        &[],
        &login_edition,
    );
    // Command utilities: standalone librustix apps (the Milestone 6b set
    // plus the ABI 1.10 utility set: editt/head/tail/wc/grep/find/du/stat/
    // chmod/cksum/sha256sum/base64/env/printenv/whoami/id/date/uname/ps/
    // kill/test/sleep/true/false/pwd) that init installs into /usr/bin
    // for PATH launch.
    for (crate_name, dir) in UTILITY_CRATES {
        let manifest = root.join("crates").join(dir).join("Cargo.toml");
        let edition = manifest_edition(&manifest);
        build_payload(
            &rustc,
            &root,
            &out_dir,
            &[("rustix_user", &runtime), ("librustix", &sdk)],
            &root.join("crates").join(dir).join("src/main.rs"),
            &root.join("crates").join(dir).join("linker.ld"),
            crate_name,
            &out_dir.join(format!("{}.elf", crate_name.replace('_', "-"))),
            &[],
            &edition,
        );
    }
    // The Rustix-targeted rustz binary: the same no_std driver as the hosted
    // CLI, using `rustix_user` open/read/write/close through `int 0x80`. The
    // opt-in `probe-rustz` init installs and runs it on Rustix. Symbols are
    // stripped because the binary is embedded in init, and the unstripped
    // symbol/string tables are not mapped at runtime.
    build_payload_with_flags(
        &rustc,
        &root,
        &out_dir,
        &[("rustix_user", &runtime), ("rustz", &rustz_rlib)],
        &root.join("crates/rustz/src/rustix_main.rs"),
        &root.join("crates/rustz/linker.ld"),
        "rustz_on_rustix",
        &out_dir.join("rustz.elf"),
        &[],
        &rustz_edition,
        &["-Copt-level=s", "-Clink-arg=--strip-all"],
    );
    build_payload(
        &rustc,
        &root,
        &out_dir,
        &[("rustix_user", &runtime)],
        &source,
        &linker_script,
        "rustix_init",
        &out_dir.join("rustix-init.elf"),
        &init_cfgs,
        &edition,
    );
}
