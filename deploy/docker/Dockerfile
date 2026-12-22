# Container images of push-messenger: one target per binary, all built from one shared
# builder stage, so building the other images reuses the first one's build.
#
#   docker build -f deploy/docker/Dockerfile --target auth -t push-messenger/auth:dev .
#   docker build -f deploy/docker/Dockerfile --target message-svc -t push-messenger/message-svc:dev .
#   docker build -f deploy/docker/Dockerfile --target gateway -t push-messenger/gateway:dev .
#   docker build -f deploy/docker/Dockerfile --target worker -t push-messenger/worker:dev .
#   docker build -f deploy/docker/Dockerfile --target audit -t push-messenger/audit:dev .
#   docker build -f deploy/docker/Dockerfile --target smoke -t push-messenger/smoke:dev .
#   docker build -f deploy/docker/Dockerfile --target load -t push-messenger/load:dev .
#
# The context is the repository root. Needs BuildKit (the default for `docker build`
# since Docker 23) for the cache mounts.

# The base images are pinned by digest (their multi-arch index), so a rebuild uses
# exactly the reviewed bytes; Dependabot proposes new digests.
FROM rust:1.100.0-slim-bookworm@sha256:bb875b0f8ce726053e259034848c471840e96bfe591fd52556178ae9a05e6126 AS builder
WORKDIR /src
COPY . .
# The registry and target caches survive between builds on the same Docker daemon; the
# binaries are copied out of the cache into the image layer. Two builds: Cargo unifies
# features within one, and the services must not be built with push-credentials' DEV
# ONLY `stub` feature or push-auth-core's `testing` feature (its public test keys), which
# push-smoke's push-dev-entra uses.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked \
        -p push-auth -p push-message-svc -p push-gateway -p push-worker -p push-audit-svc -p push-admin \
    && cargo build --release --locked -p push-smoke -p push-load \
    && mkdir /out \
    && cp target/release/push-auth target/release/push-message-svc \
        target/release/push-gateway target/release/push-worker target/release/push-audit \
        target/release/push-admin \
        target/release/push-smoke target/release/push-load target/release/push-dev-entra /out/

# glibc and libgcc, no shell, no package manager; runs as uid 65532 ("nonroot"). Debian 13:
# its glibc runs the bookworm-built binaries, and it gets security updates first (CI fails
# on a fixable HIGH or CRITICAL finding in the images, .github/workflows/ci.yml).
FROM gcr.io/distroless/cc-debian13:nonroot@sha256:46bae1955087b0be4992274c775bbc94896c664fad4a45c0ab0cbbb6d4cf47ea AS runtime

FROM runtime AS auth
COPY --from=builder /out/push-auth /usr/local/bin/push-auth
EXPOSE 8080 8081
ENTRYPOINT ["/usr/local/bin/push-auth"]

FROM runtime AS message-svc
COPY --from=builder /out/push-message-svc /usr/local/bin/push-message-svc
EXPOSE 50051 50052 50053 8081
ENTRYPOINT ["/usr/local/bin/push-message-svc"]

FROM runtime AS gateway
COPY --from=builder /out/push-gateway /usr/local/bin/push-gateway
EXPOSE 8080 8081
ENTRYPOINT ["/usr/local/bin/push-gateway"]

FROM runtime AS worker
COPY --from=builder /out/push-worker /usr/local/bin/push-worker
EXPOSE 8080 8081
ENTRYPOINT ["/usr/local/bin/push-worker"]

# push-audit, the audit sink writer (docs/audit-trail.md). It listens on no port unless the
# admin listener is on (PUSH_AUDIT_ADMIN_*). The image also carries push-admin, the operator's
# command line, for `kubectl exec` or `kubectl debug` next to the listener.
FROM runtime AS audit
COPY --from=builder /out/push-audit /usr/local/bin/push-audit
COPY --from=builder /out/push-admin /usr/local/bin/push-admin
ENTRYPOINT ["/usr/local/bin/push-audit"]

# DEV ONLY: the smoke test, and push-dev-entra for the Entra ID rehearsals on minikube
# (deploy/minikube/entra-rehearsal.ps1, entra-sign-in-rehearsal.ps1). No service image
# contains either.
FROM runtime AS smoke
COPY --from=builder /out/push-smoke /usr/local/bin/push-smoke
COPY --from=builder /out/push-dev-entra /usr/local/bin/push-dev-entra
ENTRYPOINT ["/usr/local/bin/push-smoke"]

# push-load, the explicitly targeted load harness (docs/consumer-verification.md). It
# needs a writable mounted directory for its state file and report.
FROM runtime AS load
COPY --from=builder /out/push-load /usr/local/bin/push-load
ENTRYPOINT ["/usr/local/bin/push-load"]
