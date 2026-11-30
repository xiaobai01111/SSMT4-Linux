"""按脚本为请求分配一次性故障，并记录客户端到达的阶段。"""

from dataclasses import dataclass, field
from pathlib import Path
from itertools import count
import json
import threading
import time


@dataclass
class Scenario:
    directory: Path
    lock: object = field(default_factory=threading.Lock)
    used: set = field(default_factory=set)
    requests: object = field(default_factory=lambda: count(1))
    connections: object = field(default_factory=lambda: count(1))

    def log(self, event, **fields):
        # 多条连接可乱序发完。锁使单次追加和时间戳顺序一致。
        with self.lock:
            entry = json.dumps({"event": event, "ns": time.monotonic_ns(), **fields}) + "\n"
            # 每条记录关闭后立即可由父进程读取，便于对照网络和磁盘故障窗口。
            stream = (self.directory / "requests.jsonl").open("a", encoding="utf-8")
            with stream:
                written = stream.write(entry)
        if written != len(entry):
            raise OSError("未完整写入请求日志")

    def load_rules(self, route):
        plan_path = self.directory / "scenario.json"
        # 脚本可以在一次暂停后替换来源。消耗记录沿用原规则索引。
        plan = json.loads(plan_path.read_text()) if plan_path.exists() else {}
        if route == "/file":
            return plan.get(route, [{"repeat": True}])
        return plan.get(route, [{"status": 404, "repeat": True}])

    def choose(self, route, headers):
        options = self.load_rules(route)
        rules = (((route, index), option) for index, option in enumerate(options))
        # 兑现一次性故障时持有同一把锁，并发工人不能拿到相同故障项。
        with self.lock:
            key, option = self.first_available(headers, rules)
            repeat = option.get("repeat")
            if key is not None and not repeat:
                self.used.add(key)
        return option

    def first_available(self, headers, rules):
        def match_rules(option):
            criteria = option.get("match", {})
            return all(headers.get(name) == value for name, value in criteria.items())

        for key, option in rules:
            if key not in self.used and match_rules(option):
                return key, option
        return None, {}

    def gate(self, name):
        # 两个文件分别由服务端和测试创建，测试能读到明确的到达信号。
        if name:
            (self.directory / f"{name}.reached").touch()
            await_release(self.directory / f"{name}.release")


def await_release(release):
    # 父进程若遗漏放行，测试服务也会结束此请求。
    deadline = time.monotonic() + 15
    while not release.exists():
        if time.monotonic() >= deadline:
            raise TimeoutError(f"屏障等待超时 {release.name}")
        time.sleep(0.005)
