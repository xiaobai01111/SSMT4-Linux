"""连接真实宿主和 HTTP 夹具；查询均为短连接，不持有任务或库锁。"""

from contextlib import closing, contextmanager
from dataclasses import dataclass
from pathlib import Path
import json
import os
import select
import signal
import socket
import sqlite3
import subprocess
import sys
import time

from download.packages import check_default, helper
from download.seed import BLOCK, environment


def until(observe, predicate=bool):
    deadline = time.monotonic() + 15
    while True:
        value = observe()
        if predicate(value):
            return value
        if time.monotonic() >= deadline:
            raise AssertionError(f'等待超时，最后一次观测：{value!r}')
        time.sleep(.02)


@contextmanager
def serving(http):
    script = Path(__file__).resolve().parents[1] / 'http' / 'download_server.py'
    with subprocess.Popen([sys.executable, '-B', script, http]) as child:
        try:
            until((http / 'ports').exists)
            yield
        finally:
            # 即使测试断言失败也要回收全部监听端口。
            child.terminate()
            child.wait(timeout=5)


@dataclass
class Host:
    process: subprocess.Popen
    path: str
    expected_exit: int = 0

    def frame(self, payload):
        with socket.socket(socket.AF_UNIX) as stream:
            stream.settimeout(4)
            status = stream.connect_ex(self.path)
            assert status == 0, f'连接宿主 {self.path}：{os.strerror(status)}'
            stream.sendall(payload)
            # 半关闭允许对端区分缺少换行和仍在发送，且不影响正常回执。
            stream.shutdown(socket.SHUT_WR)
            with stream.makefile('rb') as output:
                return json.loads(output.readline())

    def reply(self, op, **fields):
        return self.frame(json.dumps(dict(op=op, **fields)).encode() + b'\n')

    def value(self, op, **fields):
        answer = self.reply(op, **fields)
        assert 'value' in answer, (op, fields, answer)
        return answer['value']

    def enqueue(self, release):
        return self.value('enqueue', kind=release.split('.')[0], releaseId=release)['jobId']

    def phase(self, job, phase):
        # 稳定终态不会再变化；测试失败时直接报告宿主诊断而非等到超时。
        stable = {'complete', 'failed', 'cancelled', phase}
        row = until(lambda: self.value('get', jobId=job), lambda row: row['phase'] in stable)
        assert row['phase'] == phase, row
        return row

    def crash(self):
        # 明确断言是 SIGKILL，而不是正常结束或解包器异常退出。
        self.process.kill()
        assert self.process.wait(timeout=5) == -signal.SIGKILL
        self.expected_exit = -signal.SIGKILL


def ready_socket(stream):
    # 测试专用事务屏障宿主由 libtest 启动，其运行标题不属于协议帧。
    deadline = time.monotonic() + 12
    while select.select([stream], [], [], max(0, deadline - time.monotonic()))[0]:
        line = stream.readline()
        if not line:
            break
        # 仅忽略运行器自己的文本；如果宿主 JSON 已开始，就严格解析到行尾。
        if b'{' in line:
            return json.loads(line[line.index(b'{'):])['socket']
    raise AssertionError('宿主未宣布就绪')


@dataclass
class Fixture:
    binary: Path
    home: Path
    http: Path
    config: Path | None = None

    @property
    def root(self):
        return self.home / '.SSMT4-Linux'

    def folder(self, job):
        name = str(job)
        assert name.isascii() and name.isdecimal() and not name.startswith('0'), job
        return self.root / 'cache' / name

    def job(self, job):
        return json.loads((self.folder(job) / 'job.json').read_bytes())

    def game(self, job):
        row = self.query("SELECT record FROM download_tasks WHERE job_id=? AND kind='game'", (job,))
        return json.loads(row[0]) if row else None

    def retired(self, job):
        return self.game(job)['settled'] and self.query('SELECT done FROM game_retirements WHERE job_id=?', (job,)) == (1,)

    def transfer(self, job):
        return json.loads((self.folder(job) / 'transfer.json').read_bytes())

    def writer(self):
        # 只打开种子已建好的独立库；路径错误不能创建新数据库。
        return closing(sqlite3.connect(f'file:{self.database}?mode=rw', uri=True))

    def script(self, statement):
        with self.writer() as db:
            db.executescript(statement)

    @contextmanager
    def trigger(self, event):
        # 只阻断合法业务写入；活动日志不属于这个 SQLite 事务。
        self.script(f'CREATE TRIGGER fixture_stop {event} BEGIN SELECT fixture_checkpoint(); END')
        try:
            yield
        finally:
            self.script('DROP TRIGGER fixture_stop')

    @property
    def database(self):
        return (self.config or self.root / 'config') / 'ssmt4.sqlite3'

    def launch(self, popen=subprocess.Popen):
        # 文件系统切点只包装启动方式；生产命令、工作目录和管道协议保持不变。
        return launch_child(popen, [self.binary, 'download-center-host'], environment(self.home))

    def probe(self, remove=None):
        env = environment(self.home)
        # 只有测试二进制装载事务屏障；正常宿主完全不识别此环境变量。
        args = [os.environ['SSMT4_CHECKPOINT_EXE'], '--exact', 'install_host::at_commit', '--nocapture']
        env['SSMT4_CHECKPOINT_CHILD'] = '1'
        if remove is not None:
            env['SSMT4_CHECKPOINT_REMOVE'] = remove
        return launch_child(subprocess.Popen, args, env)

    @contextmanager
    def host(self, checkpoint=False):
        with (self.probe() if checkpoint else self.launch()) as child:
            try:
                yield from host_lifetime(child)
            finally:
                # 初始握手、断言或正常退出超时均不得留下新的持锁者。
                child.kill()

    def query(self, sql, params=()):
        # 新连接只看已经持久提交的快照，不能误见进程内回执。
        connection = sqlite3.connect(f'file:{self.database}?mode=ro', uri=True)
        with closing(connection) as db:
            return db.execute(sql, params).fetchone()

    def requests(self, release, *, method=None):
        path = self.http / 'requests.jsonl'
        # 写入者仍可能在追加下一条；只统计以换行结束的请求，不统计结束回执。
        if not path.exists():
            return []
        lines = path.read_bytes().split(b'\n')[:-1]
        rows = (json.loads(line) for line in lines)
        source = '/' + release
        # Range 为空的整包请求同样不能从恢复后的流量对照中删除。
        return [r['range'] for r in rows if r['event'] == 'request' and r['source'] == source
                and (method is None or r['method'] == method)]

    @contextmanager
    def before_extract(self, host, release):
        # 包装器已在固定的工作树中才交给调用者，此时工作目录 FD、类别锁和下载目标均已确定。
        barrier = self.home / 'hold-start'
        count = len(self.unpacked())
        barrier.touch()
        try:
            job = host.enqueue(release)
            until(self.unpacked, lambda calls: len(calls) == count + 1)
            yield job
        finally:
            barrier.unlink()

    def partial(self, host, release):
        job = host.enqueue(release)
        until((self.http / f'{release}.reached').exists)
        # HTTP 发完不代表已落盘；回执须同时属于当前代和真实的暂存 data。
        transfer = self.transfer(job)
        key = transfer['key']
        assert key['task'] == int(job) and key['number'] > 0
        receipt = self.folder(job) / f"block-{key['number']}-0.json"
        until(receipt.is_file)
        confirmed = json.loads(receipt.read_bytes())
        assert confirmed['key'] == key and confirmed['file'] == transfer['stage']['data']
        assert confirmed['value']['offset'] == 0 and confirmed['value']['length'] == BLOCK
        snapshot = host.phase(job, 'downloading')
        assert 0 < snapshot['received'] < snapshot['total'], snapshot
        return job

    def installed(self, release, job):
        return check_default(self, release, job)

    def local(self, kind):
        response = helper(self, (kind, 'local'))
        return {item['id']: item for item in json.loads(response.stdout)['versions']}

    def unpacked(self):
        log = self.home / 'extract.log'
        return log.read_text().splitlines() if log.exists() else []


def host_lifetime(child):
    host = Host(child, ready_socket(child.stdout))
    # 真实宿主以标准输入 EOF 停止；强杀用例记录预期信号，不忽略其它异常退出。
    with child.stdin:
        yield host
    assert child.wait(timeout=15) == host.expected_exit


def launch_child(popen, args, env):
    # cwd 与独立 HOME 一致，事务回调的相对握手文件不会写到开发者的工作目录。
    # 禁用管道预读，select 不会错过留在 Python 缓冲区内的就绪帧。
    return popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0, cwd=env['HOME'], env=env)
