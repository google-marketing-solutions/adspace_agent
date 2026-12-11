# Copyright 2026 Google LLC
#
# Licensed under the Apache License, Version 2.0 (the "License");
# you may not use this file except in compliance with the License.
# You may obtain a copy of the License at
#
#     https://www.apache.org/licenses/LICENSE-2.0
#
# Unless required by applicable law or agreed to in writing, software
# distributed under the License is distributed on an "AS IS" BASIS,
# WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
# See the License for the specific language governing permissions and
# limitations under the License.

# ---- chef & planner stages -------------------------------------------------
FROM lukemathwalker/cargo-chef:latest-rust-1.100-trixie AS chef
RUN apt-get update && apt-get install -y --no-install-recommends \
    cmake \
    libdbus-1-dev \
    libssl-dev \
    pkg-config \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app

FROM chef AS planner
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo chef prepare --recipe-path recipe.json

# ---- build stage -----------------------------------------------------------
FROM chef AS builder
COPY --from=planner /app/recipe.json recipe.json
# Compile third-party dependencies in a cached layer before copying src/.
RUN cargo chef cook --release --locked --recipe-path recipe.json
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY assets ./assets
RUN cargo build --release --locked

# ---- runtime stage ---------------------------------------------------------
# Python code runs server-side in Gemini (PYTHON_EXECUTOR=gemini, the default),
# so the runtime image needs nothing beyond the binary, D-Bus (for adk-cli's
# keyring dependency), and CA certificates.
FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    libdbus-1-3 \
    libssl3t64 \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=builder /app/target/release/adspace-agent /usr/local/bin/adspace-agent
COPY assets ./assets
# RUST_LOG is left unset so the binary's own default filter applies (info, with
# sqlx / hyper / h2 / reqwest at warn). On Cloud Run the log is JSON, one Cloud
# Logging entry per line (LOG_FORMAT); NO_COLOR keeps terminal colour codes out
# of the text format when that is chosen instead.
ENV HOST=0.0.0.0 PORT=8000 NO_COLOR=1
EXPOSE 8000
ENTRYPOINT ["adspace-agent"]
CMD ["serve"]
