#!/usr/bin/env bash

build_source() {
    local selector=$1
    shift
    # 只把清单当 JSON 数据；拒绝 URL 凭据、降级协议及未替换的附件占位符。
    jq -er "$@" '
      def matching($pattern): (strings | select(test($pattern))) // error("构建来源字段无效");
      def https_url: matching("\\Ahttps://[A-Za-z0-9.-]+(:[0-9]+)?(/[^[:space:][:cntrl:]]*)?\\z");
      def sha256: matching("\\A[0-9a-f]{64}\\z");
      def ref_part: matching("\\A[A-Za-z0-9][A-Za-z0-9._-]*\\z");
      def container_image: matching("\\A[a-z0-9][a-z0-9._/:@-]*\\z");
      def asset_url($asset):
        matching("\\{asset\\}") | gsub("\\{asset\\}"; $asset)
        | matching("\\A[^{}]+\\z") | https_url;
    '"$selector" "$(dirname -- "${BASH_SOURCE[0]}")/build-sources.json"
}
