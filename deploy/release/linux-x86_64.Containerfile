# 发行构建直接运行此官方镜像，不额外安装或升级系统软件包。
FROM docker.io/library/rust:1.100.0-bookworm@sha256:75d26c23c24cc6ea1cdabf0714a6bff8fd7bf3248716043fd7ae86dac7f41b94 AS build
LABEL memoswish.rust="1.100.0" memoswish.glibc="2.36"

# 此阶段仅用于独立验证原生归档，不作为容器分发制品。
FROM docker.io/library/debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e AS smoke
