# NSIS for packaging the Windows installer on a Mac. Homebrew's makensis 3.13
# crashes (std::bad_alloc) on macOS 27, so Tauri calls this instead.
FROM debian:trixie-slim
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends nsis && rm -rf /var/lib/apt/lists/*
ENTRYPOINT ["makensis"]
