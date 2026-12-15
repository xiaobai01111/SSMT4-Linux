ARG BASE_IMAGE
FROM ${BASE_IMAGE}
# 只在镜像层安装构建工具，打包本身不再访问 Fedora 软件源。
RUN dnf5 -y --disable-repo=fedora-cisco-openh264 --setopt=install_weak_deps=False install rpm-build tar && dnf5 clean all
