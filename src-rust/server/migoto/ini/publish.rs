//! 仅供宿主交付刚生成的内存计划。只读查询没有回传文件操作的入口。
use super::optimize;
use super::{BASE64_STANDARD, Engine, Value, invalid};
use crate::server::filesystem::{descriptor, open_existing};
use rustix::fs::{RenameFlags, renameat_with};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
};

// 目录句柄和计划中的逻辑位置都保留到最终发布，后者只用于核对及诊断。
struct Original<'a> {
    dir: File,
    location: &'a Path,
    name: &'a str,
    identity: &'a str,
}

impl Original<'_> {
    fn conflict(&self) -> io::Error {
        invalid(format!("3DMigoto INI 路径冲突：{}。文件已更改，请重新启动。", self.location.join(self.name).display()))
    }

    fn checked(&self) -> io::Result<File> {
        // 目录被搬走或玩家用链接替换了文件，均不能继续发布到原来的名称。
        let here = fs::read_link(descriptor(&self.dir))?;
        if here != self.location || self.dir.metadata()?.uid() != rustix::process::geteuid().as_raw() {
            return Err(self.conflict());
        }
        // 扫描和提交共用文件类型、单链接及所有者检查。
        let file = optimize::owned(&self.dir, &self.location.join(self.name)).map_err(|_| self.conflict())?;
        // 同一 inode 上的就地更新也作废旧计划。
        if optimize::identity(&file.metadata()?) != self.identity {
            return Err(self.conflict());
        }
        Ok(file)
    }

    fn disable(&self, destination: &str) -> io::Result<()> {
        let conflict = || {
            invalid(format!("3DMigoto INI 禁用路径冲突：{} → {destination}，不会覆盖已有文件。", self.location.join(self.name).display()))
        };
        // 目标必须是来源同目录内的单个禁用名称。
        if destination != format!("DISABLED_{}", self.name) {
            return Err(self.conflict());
        }
        // 计划生成后可能已有玩家文件占用名称，需按 Wine 的大小写规则再查一次。
        for entry in fs::read_dir(descriptor(&self.dir))? {
            let leaf = entry?.file_name();
            if leaf != self.name && (leaf.eq_ignore_ascii_case(self.name) || leaf.eq_ignore_ascii_case(destination)) {
                return Err(conflict());
            }
        }
        // 持有原件句柄直至重命名结束，防止 inode 在此期间被回收重用。
        let _original = self.checked()?;
        // 内核在改名的同一次操作中保留已有目标，包括悬空链接。
        renameat_with(&self.dir, self.name, &self.dir, destination, RenameFlags::NOREPLACE).map_err(|_| conflict())?;
        self.dir.sync_all()
    }

    fn copy_with_insertions(&self, file: &mut File, next: &mut File, (offsets, prefix): (&[Value], &[u8])) -> io::Result<()> {
        // 所有偏移都以未插入注释前的原文件为基准。
        let mut start = 0;
        for offset in offsets {
            let end = offset.as_u64().ok_or_else(|| self.conflict())?;
            let count = end.checked_sub(start).ok_or_else(|| self.conflict())?;
            // 短读意味着计划超出文件边界，不能截断原文继续写入。
            if io::copy(&mut file.take(count), next)? != count {
                return Err(self.conflict());
            }
            next.write_all(prefix)?;
            start = end;
        }
        // 最后一个触发器及其之后的字节也属于原始正文。
        io::copy(file, next)?;
        Ok(())
    }

    fn insert(&self, edit: &Value) -> io::Result<()> {
        let mut file = self.checked()?;
        let mode = file.metadata()?.mode() & 0o777;
        let bytes = edit["bytes"].as_str().ok_or_else(|| self.conflict())?;
        let prefix = BASE64_STANDARD.decode(bytes).map_err(|_| self.conflict())?;
        let offsets = edit["offsets"].as_array().ok_or_else(|| self.conflict())?;
        if prefix.is_empty() || offsets.is_empty() {
            return Err(self.conflict());
        }
        // 同目录下独占创建私有文件，写入时保留原件，不经字符串解码。
        let mut next = tempfile::Builder::new().prefix(".ini-").tempfile_in(descriptor(&self.dir))?;
        self.copy_with_insertions(&mut file, next.as_file_mut(), (offsets, &prefix))?;
        // 只在完整写入后恢复普通读写执行位，不继承特权位。
        next.as_file().set_permissions(fs::Permissions::from_mode(mode))?;
        next.as_file().sync_all()?;
        // 数据落盘后再次核对路径、设备号、inode 和变更时间，再以原子替换发布。
        self.checked()?;
        next.persist(descriptor(&self.dir).join(self.name)).map_err(|e| e.error)?;
        self.dir.sync_all()
    }
}

// 单条变更要么修改内容，要么禁用文件，不允许编辑器另行指定发布目录。
pub(super) fn apply(edit: &Value) -> io::Result<()> {
    let field = |key: &str| edit[key].as_str().ok_or_else(|| invalid("3DMigoto INI 变更计划不完整。"));
    let location = Path::new(field("directory")?);
    let dir = open_existing(location).map_err(|_| invalid(format!("3DMigoto INI 路径冲突：{}。", location.display())))?;
    let name = field("name")?;
    crate::server::filesystem::local_leaf(name.as_ref())?;
    let original = Original { dir, location, name, identity: field("identity")? };
    match &edit["destination"] {
        Value::Null => original.insert(edit),
        _ => original.disable(field("destination")?),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{MigotoMode, dx11, prepare, runtime_files};
    use super::*;
    use crate::server::migoto::Protocol;
    use serde_json::json;
    use std::path::PathBuf;

    const TRIGGER: &str = "  CheckTextureOverride = ps-t0\n";

    struct Fixture {
        _temp: tempfile::TempDir,
        input: Value,
        mods: PathBuf,
        shaders: PathBuf,
    }

    impl Fixture {
        fn new() -> io::Result<Self> {
            let temp = tempfile::tempdir()?;
            let input = json!({"dataDir":temp.path(),"taskId":"42","executable":"/Game.exe","options":{"delay":0},"optimizeDx11Ini":true});
            // 使用当前宿主的布局，测试不复制任务目录定位规则。
            let paths = runtime_files::layout(&input, MigotoMode::for_protocol(Protocol::Importer)?.workspace())?;
            let path = |key: &str| runtime_files::path(&paths[key]).to_owned();
            for key in ["importer", "mods", "shaders"] {
                fs::create_dir_all(path(key))?;
            }
            fs::write(path("ini"), "[Loader]\ntarget = old.exe\n")?;
            Ok(Self { _temp: temp, input, mods: path("mods"), shaders: path("shaders") })
        }

        fn edits(&self) -> io::Result<Vec<Value>> {
            // 独立获取计划以模拟查询与发布之间玩家自己修改了文件。
            let plan = dx11(&self.input)?;
            Ok(plan["edits"].as_array().expect("计划应包含变更列表").clone())
        }

        fn launch(&self) -> io::Result<()> {
            let session = prepare(&self.input, (&self.input["executable"], &Value::Null))?;
            assert!(String::from_utf8_lossy(&session).contains("target = Game.exe"));
            Ok(())
        }
    }

    #[test]
    fn group_writable_player_files_do_not_relax_cache_permissions() -> io::Result<()> {
        use crate::server::task_cache;
        let game = Fixture::new()?;
        let file = game.mods.join("normal.ini");
        fs::write(&file, TRIGGER)?;
        fs::set_permissions(&game.mods, fs::Permissions::from_mode(0o775))?;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o664))?;
        // 显式设置模式，不进程级修改并行测试共享的 umask。
        game.launch()?;
        assert_eq!(fs::read_to_string(&file)?, format!("; {TRIGGER}"));
        assert_eq!(fs::metadata(&file)?.mode() & 0o777, 0o664);
        // 同一文件和目录作为任务状态仍需拒绝。
        let dir = open_existing(&game.mods)?;
        assert!(task_cache::open_record(&dir, "normal.ini".as_ref()).is_err());
        assert!(task_cache::local_child(&open_existing(game.mods.parent().expect("工作区"))?, "Mods".as_ref()).is_err());
        Ok(())
    }

    #[test]
    fn inserts_keep_original_bytes_and_permissions_and_disable_only_once() -> io::Result<()> {
        let mut game = Fixture::new()?;
        let active = game.mods.join("normal.INI");
        let shader = game.shaders.join("D3DX.INI");
        // 代理对、混用换行和不同大小写的前缀，均需按原始字节位置插入。
        let encode = |s: &str| s.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>();
        let header = "\u{feff}; 角色 𠮷\r\n[TextureOverrideExample]\r\n";
        let first = "\tCHECKTEXTUREOVERRIDE = ps-t0\r\n";
        let last = "   CheckTextureOverride_suffix = custom";
        let bytes = encode(&format!("{header}{first}{last}"));
        fs::write(&active, &bytes)?;
        fs::set_permissions(&active, fs::Permissions::from_mode(0o640))?;
        fs::write(&shader, "shader")?;
        let mut old = File::open(&active)?;
        let edits = game.edits()?;
        assert_eq!(edits.len(), 2);
        for edit in edits {
            apply(&edit)?;
        }
        // 保留的句柄仍应读到原件，证明没有就地截断文件。
        let mut original = vec![];
        old.read_to_end(&mut original)?;
        assert_eq!(original, bytes);
        assert_eq!(fs::metadata(&active)?.mode() & 0o777, 0o640);
        // 再次执行或关闭优化均应保持第一次发布的结果。
        assert!(game.edits()?.is_empty());
        game.launch()?;
        game.input["optimizeDx11Ini"] = json!(false);
        game.launch()?;
        let expected = encode(&format!("{header}; {first}; {last}"));
        let actual = fs::read(active)?;
        assert_eq!(actual, expected);
        assert!(!shader.try_exists()?);
        assert_eq!(fs::read_to_string(game.shaders.join("DISABLED_D3DX.INI"))?, "shader");
        Ok(())
    }

    #[test]
    fn stale_plans_cannot_change_replacements_or_new_links() -> io::Result<()> {
        let game = Fixture::new()?;
        // 两类变更都测试同名、同长度的替换，避免只比较名称和大小。
        for file in [game.mods.join("active.ini"), game.shaders.join("d3dx.ini")] {
            fs::write(&file, TRIGGER)?;
            let edit = game.edits()?.remove(0);
            let next = file.with_extension("new");
            let replacement = TRIGGER.replace("ps-t0", "ps-t1");
            fs::write(&next, &replacement)?;
            fs::rename(&next, &file)?;
            assert!(apply(&edit).is_err());
            // 换入的新文件单独重新生成计划后，新增硬链接依然会使其失效。
            let fresh = game.edits()?.remove(0);
            fs::hard_link(&file, &next)?;
            assert!(apply(&fresh).is_err());
            assert_eq!(fs::read_to_string(&file)?, replacement);
            assert_eq!(fs::read_to_string(&next)?, replacement);
            fs::remove_file(file)?;
        }
        assert!(!game.shaders.join("DISABLED_d3dx.ini").try_exists()?);
        Ok(())
    }

    #[test]
    fn rejects_in_place_edit_on_same_inode() -> io::Result<()> {
        let game = Fixture::new()?;
        let path = game.mods.join("active.ini");
        fs::write(&path, TRIGGER)?;
        let initial = fs::metadata(&path)?;
        let edit = game.edits()?.remove(0);
        // 文件系统的时间缓存可能在相邻写入间不变，等待独立的时间刻度。
        let replacement = TRIGGER.replace("ps-t0", "ps-t1");
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_millis(2));
            fs::write(&path, &replacement)?;
            let current = fs::metadata(&path)?;
            assert_eq!(initial.ino(), current.ino());
            if (current.ctime(), current.ctime_nsec()) != (initial.ctime(), initial.ctime_nsec()) {
                break;
            }
        }
        assert!(apply(&edit).is_err());
        assert_eq!(fs::read_to_string(path)?, replacement);
        Ok(())
    }

    #[test]
    fn disable_rechecks_wine_names_before_rename() -> io::Result<()> {
        let game = Fixture::new()?;
        let active = game.mods.join("d3dx.ini");
        fs::write(&active, "active")?;
        let edit = game.edits()?.remove(0);
        let inode = fs::metadata(&active)?.ino();
        // 收集结束后再出现的同名文件也不能被禁用操作覆盖。
        for name in ["DISABLED_d3dx.ini", "disabled_D3DX.INI", "D3DX.INI"] {
            let other = game.mods.join(name);
            fs::write(&other, "user")?;
            assert!(apply(&edit).unwrap_err().to_string().contains("禁用路径冲突"));
            assert_eq!(fs::read_to_string(&active)?, "active");
            assert_eq!(fs::read_to_string(&other)?, "user");
            fs::remove_file(other)?;
        }
        // 移除冲突项后可以交付原来的计划，只改变名称。
        apply(&edit)?;
        assert!(!active.try_exists()?);
        let moved = game.mods.join("DISABLED_d3dx.ini");
        assert_eq!(fs::metadata(&moved)?.ino(), inode);
        assert_eq!(fs::read_to_string(moved)?, "active");
        Ok(())
    }

    #[test]
    fn late_conflict_stops_launch_before_first_mod_edit() -> io::Result<()> {
        let game = Fixture::new()?;
        let active = game.mods.join("active.ini");
        let rogue = game.mods.join("d3dx.ini");
        fs::write(&active, TRIGGER)?;
        fs::write(&rogue, "mod")?;
        assert_eq!(game.edits()?.len(), 2);
        // ShaderFixes 的冲突晚于 Mods 被发现，真实启动仍须保留全部原件。
        fs::write(game.shaders.join("d3dx.ini"), "shader")?;
        fs::write(game.shaders.join("DISABLED_d3dx.ini"), "user")?;
        assert!(game.launch().unwrap_err().to_string().contains("禁用路径冲突"));
        assert_eq!(fs::read_to_string(&active)?, TRIGGER);
        assert_eq!(fs::read_to_string(&rogue)?, "mod");
        // 解决冲突后通过同一启动入口交付整批变更。
        fs::remove_file(game.shaders.join("DISABLED_d3dx.ini"))?;
        game.launch()?;
        assert_eq!(fs::read_to_string(&active)?, format!("; {TRIGGER}"));
        assert_eq!(fs::read_to_string(game.mods.join("DISABLED_d3dx.ini"))?, "mod");
        assert_eq!(fs::read_to_string(game.shaders.join("DISABLED_d3dx.ini"))?, "shader");
        Ok(())
    }

    #[test]
    fn invalid_offsets_discard_stage_without_truncation() -> io::Result<()> {
        let game = Fixture::new()?;
        let file = game.mods.join("active.ini");
        fs::write(&file, TRIGGER)?;
        let mut edit = game.edits()?.remove(0);
        // 在写入了部分临时内容后分别模拟倒序偏移和短读。
        for offsets in [json!([]), json!([2, 1]), json!([0, TRIGGER.len() + 1])] {
            edit["offsets"] = offsets;
            assert!(apply(&edit).is_err());
            assert_eq!(fs::read_to_string(&file)?, TRIGGER);
            assert_eq!(fs::read_dir(&game.mods)?.count(), 1);
        }
        Ok(())
    }
}
