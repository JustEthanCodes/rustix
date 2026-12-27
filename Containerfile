# Podman/OCI container for Rustix development and verification.
#
# Build:  podman build -t rustix .
# Run:    podman run --rm -it -v "$PWD:/src" -w /src rustix just verify
#
# The repo is bind-mounted at /src so cargo artifacts and the boot image
# persist on the host. Toolchain components come from
# rust-toolchain.toml (channel 1.99.1, x86_64-unknown-none, rustfmt, clippy).

FROM docker.io/library/rust:1.99.1-bookworm

RUN apt-get update \
    && apt-get install --no-install-recommends -y \
        build-essential \
        ca-certificates \
        just \
        ovmf \
        python3 \
        qemu-system-x86 \
        xorriso \
    && rm -rf /var/lib/apt/lists/*

RUN rustup target add x86_64-unknown-none \
    && rustup component add rustfmt clippy

WORKDIR /src

CMD ["just", "help"]
