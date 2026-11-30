"""每组测试生成私有 CA，证书和签发密钥只留在测试临时目录。"""

import subprocess


def openssl(directory, *args):
    # 失败时向测试进程报告 OpenSSL 的实际诊断。
    subprocess.run(["openssl", *args], cwd=directory, stdout=subprocess.DEVNULL, check=True)


def issue_leaf(directory, name, address):
    options = directory / f"{name}.extensions"
    # 严格的验证器要求签发方标识，SAN 则用于区分两个 HTTPS 监听。
    options.write_text(
        f"subjectAltName=IP:{address}\nextendedKeyUsage=serverAuth\n"
        "authorityKeyIdentifier=keyid:always\n"
    )
    openssl(
        directory, "req", "-new", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256",
        "-nodes", "-subj", "/CN=SSMT4 Download Fixture", "-keyout", f"{name}.key",
        "-out", f"{name}.csr",
    )
    openssl(
        directory, "x509", "-req", "-days", "7", "-in", f"{name}.csr",
        "-CA", "ca.pem", "-CAkey", "ca.key", "-CAcreateserial",
        "-extfile", options.name, "-out", f"{name}.pem",
    )
    return directory / f"{name}.pem", directory / f"{name}.key"


def create_ca(directory):
    # 测试 CA 限定为证书签发用途，由每个用例单独交给真实 TLS 校验器。
    openssl(
        directory, "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256",
        "-nodes", "-days", "7", "-subj", "/CN=SSMT4 Loopback Test CA",
        "-addext", "basicConstraints=critical,CA:TRUE",
        "-addext", "keyUsage=critical,keyCertSign,cRLSign",
        "-keyout", "ca.key", "-out", "ca.pem",
    )
