use std::ops::Deref;
use std::rc::{ Rc, Weak };
use std::time::SystemTime;
use crate::diff::history_file::FilePackedLoc;
use std::path::Path;

use crate::app_path::AppPath;
use crate::config::Config;
use crate::core::archive_tester::ArchiveTester;
use crate::core::data::index_file::IndexFile;
use crate::core::data::index_file::VersionIndex;
use crate::core::data::version_meta::VersionMeta;
use crate::core::data::version_meta_group::VersionMetaGroup;
use crate::core::tar_writer::TarWriter;
use crate::diff::abstract_file::{ AbstractFile, BorrowIntoIterator };
use crate::diff::diff::Diff;
use crate::diff::disk_file::DiskFile;
use crate::diff::history_file::HistoryFile;
use crate::web::log::Console;

pub fn task_pack(
    version_label: String,
    change_logs: String,
    apppath: &AppPath,
    config: &Config,
    console: &Console
) -> u8 {
    // 读取更新日志
    let change_logs = match change_logs.is_empty() {
        false => change_logs,
        true => {
            // 如果没有指定更新日志，就从文件里读取
            let logs_file = apppath.working_dir.join("logs.txt");

            match std::fs::read_to_string(&logs_file) {
                Ok(text) => text,
                Err(_) => "没有更新记录".to_owned(),
            }
        }
    };

    let mut index_file = IndexFile::load_from_file(&apppath.index_file);

    if index_file.contains(&version_label) {
        console.log_error(format!("版本号已经存在: {}", version_label));
        return 1;
    }

    // 1. 读取所有历史版本，并推演出上个版本的文件状态，用于和工作空间目录对比生成文件差异
    // 读取现有更新包，并复现在history上
    console.log_debug("正在读取数据");

    let mut history = HistoryFile::new_dir("workspace_root", Weak::new());

    for (_index, meta) in index_file.read_all_metas(&apppath.public_dir) {
        history.replay_operations(&meta);
    }

    // 对比文件
    console.log_debug("正在扫描文件更改");

    let exclude_rules = &config.core.exclude_rules;
    let disk_file = DiskFile::new(apppath.workspace_dir.clone(), Weak::new());
    let mut diff = Diff::diff(&disk_file, &history, Some(exclude_rules));

    if !diff.has_diff() {
        console.log_error("目前工作目录还没有任何文件修改");
        return 1;
    }

    console.log_info(format!("{:#?}", diff));

    // 新增：处理.delete文件，标记对应文件为删除
    console.log_debug("正在扫描.delete文件");
    let delete_suffix = ".delete";
    // 创建不带排除规则的磁盘文件扫描器，确保能找到.delete文件
    let full_disk_file = DiskFile::new(apppath.workspace_dir.clone(), Weak::new());
    let delete_files = find_delete_files(&full_disk_file, delete_suffix);
    // 新增：输出扫描到的.delete文件总数
    console.log_debug(format!("扫描完成，共发现 {} 个.delete文件", delete_files.len()));
    // 处理.delete文件，添加到删除列表
    for delete_file_path in delete_files {
        // 去掉.delete后缀得到真实文件名
        let real_path = delete_file_path
            .strip_suffix(delete_suffix)
            .expect("文件路径应包含.delete后缀")
            .to_string();

        // 解析真实路径为父路径和文件名
        let path = Path::new(&real_path);
        // 获取文件名（如"test.txt"）
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .expect("无效的文件名（非UTF-8或空）"); // 明确错误原因
        // 获取父路径（如"a/b"，根目录下文件的父路径为""）
        let parent_path = path
            .parent()
            .and_then(|p| p.to_str())
            .unwrap_or(""); // 根目录下的文件，父路径为空字符串

        // 【修复3：查找父目录时容错，不使用unwrap】
        let parent = match history.find(parent_path) {
            Some(p) => p, // 正确匹配Option的Some
            None => {
                // 正确匹配Option的None
                console.log_debug(format!("父目录不存在: {}, 创建虚拟父目录", parent_path));
                HistoryFile::new_dir(parent_path, if parent_path.is_empty() {
                    // 修正downgrade调用：Rc::downgrade是关联函数
                    Rc::downgrade(history.inner()) // 而非 history.inner().downgrade()
                } else {
                    Rc::downgrade(history.inner())
                })
            }
        };

        // 创建删除记录（使用当前时间和默认值）
        let deleted_file = HistoryFile::new_file(
            file_name,
            SystemTime::now(),
            0,
            String::new(),
            Rc::downgrade(parent.inner()),
            FilePackedLoc::default()
        );

        diff.missing_files.push(deleted_file);
        console.log_debug(format!("检测到.delete文件，标记删除: {}", real_path));
    }

    // 2. 将所有“覆盖的文件”的数据和元数据写入到更新包中，同时更新元数据中每个文件的偏移值
    // 创建新的更新包，将所有文件修改写进去
    std::fs::create_dir_all(&apppath.public_dir).unwrap();
    let version_filename = format!("{}.tar", version_label);
    let version_file = apppath.public_dir.join(&version_filename);
    let mut writer = TarWriter::new(&version_file);

    // 写入每个更新的文件数据
    let mut vec = Vec::<&DiskFile>::new();

    for f in &diff.added_files {
        vec.push(f);
    }

    for f in &diff.modified_files {
        vec.push(f);
    }

    let mut counter = 1;
    for f in &vec {
        console.log_debug(format!("打包({}/{}) {}", counter, vec.len(), f.path().deref()));
        counter += 1;

        let path = f.path().to_owned();
        let disk_file = apppath.workspace_dir.join(&path);
        let open = std::fs::File::options().read(true).open(disk_file).unwrap();

        // 提供的len必须和读取到的长度严格相等
        let meta = open.metadata().unwrap();
        assert_eq!(meta.len(), f.len());

        writer.add_file(open, f.len(), &path, &version_label);
    }

    // 写入元数据
    console.log_debug("写入元数据");

    // 读取写好的更新记录
    let meta = VersionMeta::new(version_label.clone(), change_logs, diff.to_file_changes());
    let meta_group = VersionMetaGroup::with_one(meta);
    let meta_info = writer.finish(meta_group);

    // 3. 更新索引文件
    index_file.add(VersionIndex {
        label: version_label.to_owned(),
        filename: version_filename,
        offset: meta_info.offset,
        len: meta_info.length,
        hash: "no hash".to_owned(),
    });

    // 进行解压测试
    console.log_debug("正在测试");

    let mut tester = ArchiveTester::new();
    for (index, meta) in index_file.read_all_metas(&apppath.public_dir) {
        tester.feed_version(apppath.public_dir.join(&index.filename), &meta);
    }
    tester
        .finish(|e|
            console.log_debug(
                format!(
                    "{}/{} 正在测试 {} 的 {} ({}+{})",
                    e.index,
                    e.total,
                    e.label,
                    e.path,
                    e.offset,
                    e.len
                )
            )
        )
        .unwrap();

    console.log_info("测试通过，打包完成！");

    index_file.save(&apppath.index_file);

    // // 生成上传脚本
    // let context = TemplateContext {
    //     upload_files: vec![version_file.strip_prefix(&ctx.working_dir).unwrap().to_str().unwrap().to_owned()],
    //     delete_files: Vec::new(),
    // };

    // generate_upload_script(context, ctx, &version_label);

    0
}
fn find_delete_files(file: &impl AbstractFile, suffix: &str) -> Vec<String> {
    let mut result = Vec::new();

    if file.is_dir() {
        for child in file.files().iter() {
            result.extend(find_delete_files(&child, suffix));
        }
    } else {
        let path = file.path().to_string();
        if path.ends_with(suffix) {
            // 新增：输出找到的.delete文件路径
            println!("[DEBUG] 发现.delete文件: {}", path); // 临时控制台输出，确保执行到此处
            result.push(path);
        }
    }

    result
}