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
    let status = command
        .status()
        .unwrap_or_else(|_| panic!("failed to invoke rustc for {crate_name}"));
    assert!(status.success(), "failed to build {crate_name} ELF");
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
    println!("cargo:rerun-if-changed={}", source.display());
    println!("cargo:rerun-if-changed={}", linker_script.display());
    println!("cargo:rerun-if-changed={}", runtime_source.display());
    println!("cargo:rerun-if-changed={}", runtime_manifest.display());
    println!("cargo:rerun-if-changed={}", sdk_source.display());
    println!("cargo:rerun-if-changed={}", sdk_manifest.display());
    println!("cargo:rerun-if-changed={}", hello_source.display());
    println!("cargo:rerun-if-changed={}", hello_manifest.display());
    println!("cargo:rerun-if-changed={}", hello_linker_script.display());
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
    let runtime = out_dir.join("librustix_user.rlib");
    let runtime_status = Command::new(&rustc)
        .current_dir(&root)
        .arg("--crate-name")
        .arg("rustix_user")
        .arg(format!("--edition={edition}"))
        .arg("--crate-type=rlib")
        .arg("--target=x86_64-unknown-none")
        .arg("-Cpanic=abort")
        .arg("-Copt-level=2")
        .arg("-Cdebuginfo=0")
        .arg("-Ccode-model=small")
        .arg("-Crelocation-model=static")
        .arg("-Ctarget-feature=-avx,-avx2,-avx512f")
        .arg(&runtime_source)
        .arg("--out-dir")
        .arg(&out_dir)
        .status()
        .expect("failed to invoke rustc for the rustix-user runtime");
    assert!(
        runtime_status.success(),
        "failed to build rustix-user runtime"
    );

    // The Milestone 6 SDK rlib layers on rustix-user the same way standalone
    // applications consume it through Cargo; the sample payload below links
    // it through `--extern librustix`.
    let sdk_edition = manifest_edition(&sdk_manifest);
    let sdk = out_dir.join("liblibrustix.rlib");
    let sdk_status = Command::new(&rustc)
        .current_dir(&root)
        .arg("--crate-name")
        .arg("librustix")
        .arg(format!("--edition={sdk_edition}"))
        .arg("--crate-type=rlib")
        .arg("--target=x86_64-unknown-none")
        .arg("-Cpanic=abort")
        .arg("-Copt-level=2")
        .arg("-Cdebuginfo=0")
        .arg("-Ccode-model=small")
        .arg("-Crelocation-model=static")
        .arg("-Ctarget-feature=-avx,-avx2,-avx512f")
        .arg("--extern")
        .arg(format!("rustix_user={}", runtime.display()))
        .arg(&sdk_source)
        .arg("--out-dir")
        .arg(&out_dir)
        .status()
        .expect("failed to invoke rustc for the librustix SDK");
    assert!(sdk_status.success(), "failed to build librustix SDK");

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
        &[("rustix_user", &runtime)],
        &source,
        &linker_script,
        "rustix_init",
        &out_dir.join("rustix-init.elf"),
        &init_cfgs,
        &edition,
    );
}
