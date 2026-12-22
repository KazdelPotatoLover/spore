# 先按 README 在构建机编译静态 Linux x86_64 程序。
FROM alpine:3.23
RUN mkdir /data && chown 10001:10001 /data
COPY target/x86_64-unknown-linux-gnu/release/spore /usr/local/bin/spore
COPY examples/simulation.toml /etc/spore.toml
USER 10001:10001
WORKDIR /data
ENTRYPOINT ["/usr/local/bin/spore"]
CMD ["simulate", "--config", "/etc/spore.toml"]
