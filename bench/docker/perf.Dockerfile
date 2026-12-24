# perf for recording real profiles of the workloads (perf binary from Ubuntu's linux-tools).
FROM ubuntu:24.04
RUN apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends linux-tools-generic binutils >/dev/null \
    && ln -s "$(ls /usr/lib/linux-tools-*/perf | head -n 1)" /usr/local/bin/perf \
    && rm -rf /var/lib/apt/lists/*
