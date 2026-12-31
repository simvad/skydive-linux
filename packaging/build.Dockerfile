# What the packages are built in: the oldest system they are for, since a program runs only where the C library is as new as here.
#   docker build -t skydive-build -f packaging/build.Dockerfile packaging
#   docker run --rm -v "$PWD:/src" -w /src skydive-build tools/build-all
FROM ubuntu:24.04
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      build-essential ca-certificates cmake curl desktop-file-utils git libatspi2.0-dev libgtk-3-dev \
      libgtk-layer-shell0 libwayland-dev libwebkit2gtk-4.1-dev libxkbcommon0 ninja-build pkg-config pulseaudio-utils rpm zstd \
  && rm -rf /var/lib/apt/lists/*
ENV RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo PATH=/opt/cargo/bin:$PATH
RUN curl --proto '=https' -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable && chmod -R a+rwX /opt/cargo /opt/rustup
