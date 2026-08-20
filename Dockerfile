# --- Stage 1: Builder ---
# 使用官方的 Rust 镜像作为构建环境
FROM rust:1.80 as builder

# 设置工作目录
WORKDIR /usr/src/iprelay

# 复制项目文件
COPY . .

# 构建项目
# 使用 --locked 防止在构建过程中更新 Cargo.lock
RUN cargo build --release --locked


# --- Stage 2: Final Image ---
# 使用一个轻量级的 Debian 镜像作为最终的运行环境
FROM debian:slim

# 从 builder 阶段复制编译好的二进制文件和配置文件
COPY --from=builder /usr/src/iprelay/target/release/iprelay /usr/local/bin/iprelay
COPY --from=builder /usr/src/iprelay/iprelay.toml /etc/iprelay/iprelay.toml

# 暴露程序需要的端口
# 这些是默认端口，实际运行时可以映射到主机的任意端口
EXPOSE 8080 1080 8000

# 设置默认的启动命令
# 容器启动时，会执行 iprelay run
CMD ["iprelay", "run"]
