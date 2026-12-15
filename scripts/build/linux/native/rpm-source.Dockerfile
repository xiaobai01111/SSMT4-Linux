ARG BASE_IMAGE
FROM ${BASE_IMAGE}
# 预装构建依赖，下一步用 --network none 重建，不挂载源码或开发者的包缓存。
RUN dnf5 -y --disable-repo=fedora-cisco-openh264 --setopt=install_weak_deps=False install \
    rpm-build rpm-sign gnupg2 cargo rust gcc gcc-c++ make pkgconf-pkg-config \
    glibc-devel.i686 libgcc.i686 libatomic.i686 libatomic.x86_64 vulkan-headers xz python3 tar gzip jq unzip \
    findutils grep sed diffutils shadow-utils && dnf5 clean all
RUN useradd --create-home builder
