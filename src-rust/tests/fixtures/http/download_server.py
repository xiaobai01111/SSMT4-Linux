"""面向 Rust 下载器测试的 HTTP/1.1 服务，仅在回环地址监听。"""

from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlsplit
import ssl
import sys
import time

from download_response import assemble_headers, encode_chunk, select_bytes
from download_scenario import Scenario
from tls_identity import create_ca, issue_leaf


class DownloadHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def setup(self):
        super().setup()
        self.scenario = self.server.scenario
        # 同一个 handler 能处理此连接上后续的 keep-alive 请求。
        with self.scenario.lock:
            self.connection_id = next(self.scenario.connections)

    def log_message(self, *args):
        # 结构化请求日志已记录 Range、连接身份及响应决策。
        pass

    def respond(self):
        route = urlsplit(self.path).path
        with self.scenario.lock:
            request_id = next(self.scenario.requests)
        options = self.scenario.choose(route, self.headers)
        response = select_bytes(options, self.headers, self.scenario.directory)
        self.record_request(request_id, response[0])
        sent = self.transfer(options, response)
        self.scenario.log("end", id=request_id, written=sent, closed=self.close_connection)

    # 标准库按方法名调用，HEAD 和 GET 共用同一份响应选择及记录逻辑。
    do_HEAD = respond
    do_GET = respond

    def record_request(self, request_id, status):
        self.scenario.log(
            "request", id=request_id, connection=self.connection_id, status=status,
            scheme=self.server.scheme, source=self.path, method=self.command,
            range=self.headers.get("Range"), if_range=self.headers.get("If-Range"),
        )

    def transfer(self, options, response):
        try:
            return self.send_response_bytes(options, response)
        except (ConnectionError, TimeoutError, ssl.SSLError):
            # 模拟暂停和超时时，客户端可能主动关闭成功接收过数据的连接。
            self.close_connection = True
            return None

    def send_response_bytes(self, options, response):
        gate = options.get("gate_headers")
        self.scenario.gate(gate)
        # 暂缓发头用于测连接已建立、HTTP 响应仍未开始的超时。
        delay_ms = options.get("delay_headers_ms", 0)
        time.sleep(delay_ms / 1000)
        disconnected = options.get("disconnect", False)
        if disconnected:
            self.close_connection = True
            return 0
        self.write_headers(options, response)
        if self.command == "HEAD":
            return 0
        short = options.get("short")
        return self.write_body(options, response[1][:short])

    def write_headers(self, options, response):
        raw = options.get("raw_headers")
        if raw is not None:
            # 可仅发送半个响应头，再在 EOF 屏障保持连接开启。
            self.close_connection = True
            return self.write_packet(raw.encode("ascii"))
        status, body, content_range = response
        self.send_response_only(status)
        for name, value in assemble_headers(options, content_range, len(body)):
            self.send_header(name, str(value))
        return self.end_headers()

    def write_packet(self, packet):
        # 编码标记也必须完整发送，否则服务端会记录此次写入异常。
        written = self.wfile.write(packet)
        if written != len(packet):
            raise OSError("响应未完整写入连接")

    def write_body(self, options, body):
        delay_ms = options.get("delay_body_ms", 0)
        time.sleep(delay_ms / 1000)
        split, gate = options.get("gate_body", [0, None])
        framing = options.get("framing", "length")
        self.write_packet(encode_chunk(body[:split], framing))
        paced = options.get("paced_gate")
        if paced:
            split = self.pace_until_release(body, (split, gate, framing))
        else:
            self.scenario.gate(gate)
        self.write_packet(encode_chunk(body[split:], framing))
        # chunked 尾帧之后，客户端无须等服务端关闭便可确认正文结束。
        eof_gate = options.get("gate_eof")
        self.scenario.gate(eof_gate)
        if framing == "chunked":
            self.write_packet(b"0\r\n\r\n")
        return len(body)

    def pace_until_release(self, body, barrier):
        # 桌面手动操作可能超过普通屏障超时。慢速送出真实字节，使读取保持活跃。
        offset, gate, framing = barrier
        release = self.scenario.directory / f"{gate}.release"
        release.with_suffix(".reached").touch()
        deadline = time.monotonic() + 600
        while time.monotonic() < deadline:
            if release.exists():
                return offset
            # 十分钟内不会送完一个确认块；暂停应关闭该连接，不会推进下一块。
            packet = body[offset:min(offset + 128, len(body) - 1)]
            self.write_packet(encode_chunk(packet, framing))
            offset += len(packet)
            time.sleep(.1)
        raise TimeoutError(f"交互屏障超时：{gate}")


class Server(ThreadingHTTPServer):
    @classmethod
    def bind(cls, scenario, identity=None):
        server = cls(("127.0.0.1", 0), DownloadHandler)
        server.scenario = scenario
        server.scheme = "https" if identity else "http"
        if identity:
            server.tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            server.tls.load_cert_chain(*identity)
        return server

    def finish_request(self, request, address):
        # 握手放到工人线程，一个 TLS 黑洞不会阻挡其他连接的 accept。
        if self.scheme == "http":
            return super().finish_request(request, address)
        request.settimeout(10)
        with self.tls.wrap_socket(request, server_side=True) as encrypted:
            return super().finish_request(encrypted, address)

    def handle_error(self, request, address):
        # 使用错误 CA 或主机名的客户端会主动放弃握手。
        if not isinstance(sys.exc_info()[1], (ssl.SSLError, ConnectionError, TimeoutError)):
            super().handle_error(request, address)

    def shutdown_request(self, request):
        # TLS 封装已接管并关闭原来的描述符。
        if request.fileno() != -1:
            super().shutdown_request(request)


def wait_for_clients(listeners):
    # 测试进程独占这些监听，父进程结束本进程时所有连接同时关闭。
    with ThreadPoolExecutor(max_workers=len(listeners)) as threads:
        tasks = [threads.submit(server.serve_forever) for server in listeners]
        for task in tasks:
            task.result()


def serve(directory):
    create_ca(directory)
    scenario = Scenario(directory)
    identities = [None, issue_leaf(directory, "valid", "127.0.0.1"), issue_leaf(directory, "wrong-name", "127.0.0.2")]
    with ExitStack() as handles:
        listeners = [handles.enter_context(Server.bind(scenario, identity)) for identity in identities]
        ports = directory / "ports.tmp"
        # 全部监听 socket 已建好，一次原子替换宣布端口。
        ports.write_text("".join(f"{server.server_port}\n" for server in listeners))
        ports.replace(directory / "ports")
        wait_for_clients(listeners)


if __name__ == "__main__":
    serve(Path(sys.argv[1]).resolve())
