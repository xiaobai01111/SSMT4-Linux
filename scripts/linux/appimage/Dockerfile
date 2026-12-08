ARG BASE_IMAGE
FROM ${BASE_IMAGE}
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates curl jq file patchelf desktop-file-utils libgtk-3-0 libgtk-4-1 \
    libnss3 libnspr4 libasound2 libgbm1 libxkbcommon0 libvulkan1 libegl1 libgl1 \
    && rm -rf /var/lib/apt/lists/*

# 以官方发布元数据中的 SHA-256 校验工具和静态 type-2 runtime。
ARG APPIMAGE_RELEASES
COPY fetch-tools.sh release-digest.jq /tmp/
RUN sh /tmp/fetch-tools.sh && rm /tmp/fetch-tools.sh /tmp/release-digest.jq
