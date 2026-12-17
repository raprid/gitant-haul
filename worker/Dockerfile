# gitant-worker: runs the agent jobs of a gitant server, from inside a container.
#
# Build from the root of the repository:
#
#   docker build -f worker/Dockerfile -t gitant-worker .
#
# Run (the token comes from Settings → Workers in gitant):
#
#   docker run -d --name gitant-worker \
#     -e GITANT_URL=http://host.docker.internal:7300 \
#     -e GITANT_WORKER_TOKEN=... \
#     -v gitant-worker-home:/home/worker \
#     gitant-worker
#
# The volume keeps the logins of the agents' CLIs and the clones of the repositories.
# Log in to Claude Code, Codex and GitHub from Settings → Workers once the worker is connected.

FROM rust:1-slim-trixie AS build
WORKDIR /src
# The worker needs only itself and the protocol it shares with the server, so the server is left out.
RUN printf '[workspace]\nresolver = "3"\nmembers = ["worker", "protocol"]\n' > Cargo.toml
COPY Cargo.lock ./Cargo.lock
COPY protocol ./protocol
COPY worker/Cargo.toml ./worker/Cargo.toml
COPY worker/src ./worker/src
RUN cargo build --release -p gitant-worker && strip target/release/gitant-worker

FROM debian:trixie-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl git gh nodejs npm procps openssh-client tini sudo \
 && rm -rf /var/lib/apt/lists/*
# The agents' CLIs. They are installed for everyone; their logins live in the home volume.
RUN npm install -g @anthropic-ai/claude-code @openai/codex && npm cache clean --force
COPY --from=build /src/target/release/gitant-worker /usr/local/bin/gitant-worker
# The setup script of a repository (approved in gitant) installs what its agents need, with sudo.
# What it installed is noted outside the volume, so that a new container runs it again.
RUN useradd --create-home --shell /bin/bash worker \
 && echo "worker ALL=(ALL) NOPASSWD:ALL" > /etc/sudoers.d/worker && chmod 440 /etc/sudoers.d/worker \
 && mkdir -p /var/lib/gitant-worker && chown worker:worker /var/lib/gitant-worker
USER worker
WORKDIR /home/worker
ENV GITANT_WORKER_HOME=/home/worker/.gitant-worker \
    # The container is the boundary: the sandbox of the operating system is not available inside it.
    GITANT_WORKER_SANDBOX=off \
    # Setup scripts run here, and only here: never on a worker outside a container.
    GITANT_WORKER_SETUP=allow \
    GITANT_WORKER_JOBS=2 \
    # Shell profiles are not read when agents run, so the usual places of toolchains are on the PATH.
    PATH=/home/worker/.cargo/bin:/home/worker/.local/bin:/home/worker/go/bin:/usr/local/go/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
VOLUME /home/worker
# tini reaps the processes the agents leave behind (the worker would otherwise be PID 1).
ENTRYPOINT ["tini", "--", "gitant-worker"]
CMD ["serve"]
