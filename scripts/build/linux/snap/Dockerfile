ARG BASE_IMAGE
FROM ${BASE_IMAGE}
# 不启动 snapd 服务；snap pack 在断网容器内用 squashfs-tools 生成应用包。
RUN printf '#!/bin/sh\nexit 101\n' > /usr/sbin/policy-rc.d && chmod 755 /usr/sbin/policy-rc.d \
    && apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    snapd ca-certificates patchelf squashfs-tools libgtk-3-0t64 libgtk-4-1 \
    libnss3 libnspr4 libasound2t64 libgbm1 libxkbcommon0 libvulkan1 libegl1 libgl1 \
    && rm -rf /var/lib/apt/lists/*
