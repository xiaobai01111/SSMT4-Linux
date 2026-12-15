//! 只信任 XXMI 官方发布密钥。清单不能自行指定签名算法或替换公钥。
use super::*;
use base64::prelude::*;
use ring::signature::{ECDSA_P384_SHA256_ASN1, UnparsedPublicKey};
use std::io::Read;

// 上游 MigotoPackage 的 P-384 公钥，采用 SEC1 非压缩点编码。
const KEY: &str =
    "BGGnN+drkRimYeizsCtH1Q1v06chAhH50bVKfmz9jyTz+t0ljpCd2v3faQJz32Hs0VSdYVo2baUU0/BxADf2+JlqSb6juN0gBFf9UOr8/UZP1b0Vd42egf7ZqlZyHhyhGw==";
const LIMIT: u64 = 65536;

fn missing(name: &str) -> io::Error {
    invalid(format!("3DMigoto 缺少有效的 {name}。"))
}

// 已发布的任务文件需要通过宿主的普通文件和归属检查。
pub(super) fn required(dir: &File, name: &str) -> io::Result<File> {
    let file = task_cache::open_record(dir, name.as_ref()).map_err(|_| missing(name))?.ok_or_else(|| missing(name))?;
    if file.metadata()?.len() == 0 {
        return Err(missing(name));
    }
    Ok(file)
}

fn signed(file: File, name: &str, signatures: &Value) -> io::Result<Vec<u8>> {
    let failed = || invalid(format!("XXMI 运行库签名无效：{name}。"));
    let key = BASE64_STANDARD.decode(KEY).expect("内置 XXMI 公钥");
    let signature = BASE64_STANDARD.decode(signatures[name].as_str().ok_or_else(failed)?).map_err(|_| failed())?;
    // 按解包上限约束内存，后续写入的就是本次已验签的字节。
    let mut data = Vec::new();
    let size = file.take(packages::archive::UNPACKED_LIMIT + 1).read_to_end(&mut data)?;
    if size as u64 > packages::archive::UNPACKED_LIMIT {
        return Err(failed());
    }
    UnparsedPublicKey::new(&ECDSA_P384_SHA256_ASN1, key).verify(&data, &signature).map_err(|_| failed())?;
    Ok(data)
}

fn manifest(file: File) -> io::Result<(Vec<u8>, Value)> {
    // 运行时只需要三个签名，沿用旧部署更严格的 64 KiB 读取上限。
    let mut bytes = Vec::new();
    if file.take(LIMIT + 1).read_to_end(&mut bytes)? as u64 > LIMIT {
        return Err(invalid("XXMI 运行库签名清单过大。"));
    }
    let record: Value = serde_json::from_slice(&bytes).map_err(|_| invalid("XXMI 运行库签名清单无效。"))?;
    // Bridge 只接收实际使用的三个签名，不传递上游清单的其它字段。
    let mut signatures = json!({});
    for name in &importer_layout()?.libraries {
        signatures[name] = record["signatures"][name].clone();
    }
    Ok((bytes, signatures))
}

fn write(dir: &File, name: &str, data: &[u8]) -> io::Result<()> {
    File::create_new(descriptor(dir).join(name))?.write_all(data)
}

pub(super) fn install(source: &Path, (library, importer): (&File, &File), installed: &mut Vec<String>) -> io::Result<()> {
    let layout = importer_layout()?;
    let source = source.canonicalize()?;
    let open = |name: &str| super::super::runtime_files::open(&source.join(name), &missing(name).to_string());
    let (bytes, signatures) = manifest(open(packages::MANIFEST)?)?;
    write(library, packages::MANIFEST, &bytes)?;
    installed.push(format!("{}/{}", layout.library_folder, packages::MANIFEST));
    // 以单次读取的签名内容生成源库和私有副本，验签后不重开解压目录。
    for name in &importer_layout()?.libraries {
        let data = signed(open(name)?, name, &signatures)?;
        write(library, name, &data)?;
        write(importer, name, &data)?;
        installed.extend([format!("{}/{name}", layout.library_folder), format!("{}/{name}", layout.folder)]);
    }
    Ok(())
}

pub(super) struct Verified {
    pub signatures: Value,
    pub missing: Vec<&'static str>,
    library: File,
}

impl Verified {
    pub(super) fn restore(&self, importer: &File, name: &str) -> io::Result<()> {
        // 再次验证源库签名，独占新建，不覆盖已经出现的同名文件或链接。
        let bytes = signed(required(&self.library, name)?, name, &self.signatures)?;
        write(importer, name, &bytes)?;
        Ok(())
    }
}

fn check_names(importer: &File) -> io::Result<()> {
    // Wine 不区分大小写。异名副本不能遮蔽已签名的库。
    for item in fs::read_dir(descriptor(importer))? {
        let name = item?.file_name();
        let lower = name.to_ascii_lowercase();
        if name != lower && importer_layout()?.libraries.iter().any(|expected| lower == expected.as_str()) {
            return Err(invalid(format!("3DMigoto 私有运行库路径冲突：{}。", name.to_string_lossy())));
        }
    }
    Ok(())
}

pub(super) fn inspect(dir: &File, importer: &File) -> io::Result<Verified> {
    // 离线启动只依赖任务内的已发布材料，原始解压路径可以不存在。
    let layout = importer_layout()?;
    let library = local_child(dir, layout.library_folder.as_ref())?;
    required(importer, &layout.config)?;
    let (_, signatures) = manifest(required(&library, packages::MANIFEST)?)?;
    check_names(importer)?;
    let mut absent = Vec::new();
    for name in &importer_layout()?.libraries {
        signed(required(&library, name)?, name, &signatures)?;
        // 只有真实缺项可以进入补齐列表。链接或设备属于无效副本。
        let file = task_cache::open_record(importer, name.as_ref()).map_err(|_| missing(name))?;
        if let Some(file) = file {
            signed(file, name, &signatures)?;
        } else {
            absent.push(name.as_str());
        }
    }
    Ok(Verified { library, signatures, missing: absent })
}
