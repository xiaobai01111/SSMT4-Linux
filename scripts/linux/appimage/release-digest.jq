# 不把同名的其他附件或其他发布的校验值用于当前下载。
.assets | map(select(.name == $asset)) | select(length == 1) | .[0]
| select(.browser_download_url == $url) | .digest
| strings | select(test("\\Asha256:[a-f0-9]{64}\\z"))
