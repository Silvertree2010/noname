FROM debian:bookworm-slim
ARG TARGETARCH
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl bash git ripgrep less \
 && rm -rf /var/lib/apt/lists/*
COPY bin/${TARGETARCH}/noname /usr/local/bin/noname
COPY entrypoint.sh /usr/local/bin/noname-entry
ENV PATH=/root/.local/bin:$PATH TERM=xterm-256color COLORTERM=truecolor
WORKDIR /work
LABEL org.opencontainers.image.source="https://github.com/noname-tools/noname" \
      org.opencontainers.image.description="A quiet terminal UI (TUI) for Claude Code, written in Rust" \
      org.opencontainers.image.licenses="AGPL-3.0-only"
ENTRYPOINT ["/usr/local/bin/noname-entry"]
