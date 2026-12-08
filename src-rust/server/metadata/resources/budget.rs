//! 正常批次保留独立的原件、副本及发布文件；续作不重新预估已暂存的数据。
use super::{Changes, Disk, GAME, Item, StageBudget, configuration, game, optional};
use crate::server::metadata::plan::StageFiles;
use std::{collections::BTreeSet, ffi::OsStr, fs::File, io};

pub(super) fn include(
    budget: &mut StageBudget,
    (data, root): (&File, Option<&File>),
    (item, changes): (&Item, &Changes),
) -> io::Result<()> {
    budget.include_resources(root.unwrap_or(data), root.is_none(), |files| {
        files.directories(1)?; // 暂存目录完成后改名为档案，不另建目录。
        let mut missing_parents = BTreeSet::new();
        // 路径是已核验的 ASCII 白名单。日志按固定头、每项身份及摘要估算，不读取原件内容。
        let mut journal = 256;
        for (path, after) in changes {
            let original = source_cost(root, &item.kind, path)?;
            include_original(files, original, after.is_some().then_some(&mut missing_parents))?;
            journal += 640 + path.len() as u64;
            if let Some(bytes) = after {
                // 保留私有候选及发布副本，不预支可能仍被打开的原文件所占空间。
                files.file(bytes.len() as u64)?;
                files.file(bytes.len() as u64)?;
            }
        }
        files.file(journal)
    })
}

// 父目录存在但原件缺失时，只计候选，不会重计已经存在的目录。
enum SourceCost<'a> {
    Original(u64),
    Parent(&'a str),
    None,
}

fn include_original<'a>(files: &mut StageFiles, cost: SourceCost<'a>, parents: Option<&mut BTreeSet<&'a str>>) -> io::Result<()> {
    match (cost, parents) {
        (SourceCost::Original(bytes), _) => files.file(bytes),
        // 只有写入候选会创建父目录；一个父目录即使有多个候选也只计一次。
        (SourceCost::Parent(name), Some(parents)) => {
            if parents.insert(name) {
                files.directories(1)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn source_cost<'a>(root: Option<&File>, kind: &str, path: &'a str) -> io::Result<SourceCost<'a>> {
    if let Some((parent, name)) = existing_parent(root, kind, path)? {
        let original = configuration::raw_file(&parent, name)?;
        return original.map_or(Ok(SourceCost::None), |file| Ok(SourceCost::Original(file.metadata()?.len())));
    }
    Ok(path.rsplit_once('/').map_or(SourceCost::None, |(directory, _)| SourceCost::Parent(directory)))
}

fn existing_parent<'a>(root: Option<&File>, kind: &str, path: &'a str) -> io::Result<Option<(File, &'a OsStr)>> {
    let Some(root) = root else { return Ok(None) };
    optional(if kind == GAME { game::parent(root, path, false) } else { Disk::parent_at(root, path, false) })
}
