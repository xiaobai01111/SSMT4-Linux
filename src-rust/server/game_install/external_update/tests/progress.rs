//! 在临时目录中覆盖逐文件和 Sophon 两种正文表，不依赖网络或时钟。

use super::*;

const BODY: &str = "nested/body.dat";
const EMPTY: &str = "empty";
const MISSING: &str = "missing";
const REQUIRED: &[u8] = b"required";

type Event = (usize, usize, String, u64, u64);

fn plans(body: &[u8]) -> [Plan; 2] {
    let direct = plan(vec![asset(BODY, body), asset(EMPTY, b""), asset(MISSING, REQUIRED)]);
    // Sophon 的传输块数与正文数不同，避免把块数误报成文件总数。
    let mut sophon = plan(vec![asset("block-a", b"one"), asset("block-b", b"two")]);
    sophon.entry = BODY.to_owned();
    let mut first = block_file(BODY, body, &[0]);
    first.blocks[0].bytes = body.len() as u64;
    let mut last = block_file(MISSING, REQUIRED, &[1]);
    last.blocks[0].bytes = REQUIRED.len() as u64;
    sophon.install =
        Install::Blocks { files: vec![first, block_file(EMPTY, b"", &[]), last], unpacked_bytes: (body.len() + REQUIRED.len()) as u64 };
    [direct, sophon]
}

fn capture<T>(run: impl FnOnce(&mut dyn FnMut(usize, usize, &str, u64, u64)) -> io::Result<T>) -> (io::Result<T>, Vec<Event>) {
    let mut events = Vec::new();
    // 路径由冻结计划借出，只在夹具中保存快照供后续断言。
    let result = run(&mut |done, total, path, read, size| events.push((done, total, path.to_owned(), read, size)));
    (result, events)
}

fn event(done: usize, path: &str, (read, size): (u64, u64)) -> Event {
    (done, 3, path.to_owned(), read, size)
}

fn check_body(events: &[Event], len: usize, done: usize) -> &[Event] {
    let (samples, rest) = events.split_at(events.partition_point(|sample| sample.2 == BODY));
    let size = len as u64;
    // 文件计数仍为零时必须观察到真实中间读取量，不依赖具体分块大小。
    assert_eq!(samples.first(), Some(&event(0, BODY, (0, size))));
    assert!(samples.iter().any(|(done, _, _, read, _)| *done == 0 && *read > 0 && *read < size));
    // 旧件散列不能把已经读过的字节再次计入，也不能重置进度。
    assert!(samples.windows(2).all(|pair| pair[0].3 <= pair[1].3));
    assert!(samples.iter().all(|(_, total, _, read, local)| *total == 3 && *read <= size && *local == size));
    assert_eq!(samples.last(), Some(&event(done, BODY, (size, size))));
    rest
}

#[test]
fn reports_mid_file_scan_and_verify_then_empty_and_missing_targets() -> io::Result<()> {
    let (tree, root) = temp_root()?;
    let body = vec![0x4a; 192 * 1024 + 7];
    fs::create_dir(tree.path().join("nested"))?;
    source(&tree.path().join(BODY), &body)?;
    source(&tree.path().join(EMPTY), b"")?;
    // 空文件和缺失文件都没有可读字节，但只有扫描可正常完成缺失文件。
    let tail = [event(1, EMPTY, (0, 0)), event(2, EMPTY, (0, 0)), event(2, MISSING, (0, 0)), event(3, MISSING, (0, 0))];
    for plan in plans(&body) {
        let (delta, scanned) = capture(|report| scan(&root, &plan, report));
        assert_eq!(delta?.changes[0].path, MISSING);
        assert_eq!(check_body(&scanned, body.len(), 1), &tail[..]);

        // 校验失败停在第一个缺失项，已经验收的空文件仍计入完成数。
        let (result, verified) = capture(|report| verify(&root, &plan, report));
        assert!(result.is_err());
        assert_eq!(check_body(&verified, body.len(), 1), &tail[..3]);
    }
    Ok(())
}

#[test]
fn reports_modified_file_bytes_once_and_no_reads_on_verify_length_mismatch() -> io::Result<()> {
    let (tree, root) = temp_root()?;
    fs::create_dir(tree.path().join("nested"))?;
    let target = tree.path().join(BODY);
    let body = vec![0x4a; 192 * 1024 + 7];
    let modified = vec![0x51; body.len() + 9];
    for plan in plans(&body) {
        // 等长损坏触发官方摘要比较，异长损坏则只在扫描时读取旧件证据。
        for local in [&modified[..body.len()], &modified[..]] {
            source(&target, local)?;
            let (delta, scanned) = capture(|report| scan(&root, &plan, report));
            assert!(delta?.changes[0].is_replacement());
            check_body(&scanned, local.len(), 1);
        }
        let (result, verified) = capture(|report| verify(&root, &plan, report));
        assert!(result.is_err());
        assert_eq!(verified, [event(0, BODY, (0, modified.len() as u64))]);
    }
    Ok(())
}
