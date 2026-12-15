ARG BASE_IMAGE
FROM ${BASE_IMAGE}
# 32 位探针构建时需要 multilib；不会把编译器作为应用依赖交付。
RUN apt-get update && apt-get install -y --no-install-recommends gcc-multilib libvulkan-dev pkg-config && rm -rf /var/lib/apt/lists/*
