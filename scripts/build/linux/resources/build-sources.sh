#!/usr/bin/env bash

build_source() {
    local selector=$1 manifest
    shift
    # 清单由 Python 3.11+ 标准库解析。即使调用方没有启用 pipefail，解析失败也必须停止。
    manifest=$(python3 -I - "$(dirname -- "${BASH_SOURCE[0]}")/build-sources.toml" <<'PY'
import json
import sys
import tomllib
from pathlib import Path

try:
    source = Path(sys.argv[1]).read_text(encoding="utf-8")
    print(json.dumps(tomllib.loads(source), allow_nan=False))
except (OSError, ValueError, TypeError) as error:
    sys.exit(f"无法读取构建来源 {sys.argv[1]}：{error}")
PY
    ) || return
    # 复用打包器与 CI 的字段校验，拒绝 URL 凭据、降级协议及未替换的附件占位符。
    jq -er "$@" '
      def matching($pattern): (strings | select(test($pattern))) // error("构建来源字段无效");
      def https_url: matching("\\Ahttps://[A-Za-z0-9.-]+(:[0-9]+)?(/[^[:space:][:cntrl:]]*)?\\z");
      def sha256: matching("\\A[0-9a-f]{64}\\z");
      def ref_part: matching("\\A[A-Za-z0-9][A-Za-z0-9._-]*\\z");
      def container_image: matching("\\A[a-z0-9][a-z0-9._/:@-]*\\z");
      def asset_url($asset):
        matching("\\{asset\\}") | gsub("\\{asset\\}"; $asset)
        | matching("\\A[^{}]+\\z") | https_url;
    '"$selector" <<< "$manifest"
}
