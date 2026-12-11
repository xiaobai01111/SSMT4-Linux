ARG BASE_IMAGE
FROM ${BASE_IMAGE}
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates curl jq file patchelf desktop-file-utils libgtk-3-0 libgtk-4-1 \
    libnss3 libnspr4 libasound2 libgbm1 libxkbcommon0 libvulkan1 libegl1 libgl1 \
    && rm -rf /var/lib/apt/lists/*

# 附件已在宿主机按官方发布摘要校验，保留旧版 Docker 构建器可用的文件权限。
COPY appimagetool /usr/local/bin/appimagetool
COPY appimage-runtime-x86_64 /usr/local/share/appimage-runtime-x86_64
