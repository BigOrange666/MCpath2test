use std::rc::{ Rc, Weak };
use std::time::SystemTime; // 新增：导入SystemTime
use crate::diff::abstract_file::{ AbstractFile, BorrowIntoIterator }; // 新增：导入AbstractFile trait BorrowIntoIterator
use crate::diff::history_file::FilePackedLoc; // 新增：导入FilePackedLoc
use std::path::Path;

use crate::app_path::AppPath;
use crate::config::Config;
use crate::core::data::index_file::IndexFile;
use crate::diff::diff::Diff;
use crate::diff::disk_file::DiskFile;
use crate::diff::history_file::HistoryFile;
use crate::web::log::Console;

pub fn task_check(apppath: &AppPath, config: &Config, console: &Console) -> u8 {
    // 读取现有更新包，并复现在history上
    let index_file = IndexFile::load_from_file(&apppath.index_file);

    console.log_debug("正在读取数据");

    let mut history = HistoryFile::new_empty();

    for (_index, meta) in index_file.read_all_metas(&apppath.public_dir) {
        history.replay_operations(&meta);
    }

    // 对比文件（第一次扫描，受exclude_rules影响）
    console.log_debug("正在扫描文件更改");

    let exclude_rules = &config.core.exclude_rules;
    let disk_file = DiskFile::new(apppath.workspace_dir.clone(), Weak::new());
    let mut diff = Diff::diff(&disk_file, &history, Some(&exclude_rules)); // 使用mut声明

    // 第二次扫描：查找带.delete后缀的文件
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

    // 输出更新后的文件差异
    console.log_info(format!("{:#?}", diff));
    console.log_info(format!("{}", diff));

    0
}
// 添加辅助函数用于查找所有带特定后缀的文件
// 修改辅助函数中的递归调用部分
fn find_delete_files(file: &impl AbstractFile, suffix: &str) -> Vec<String> {
    let mut result = Vec::new();

    if file.is_dir() {
        for child in file.files().iter() {
            // 对child添加引用符号&，因为函数期望接收&impl AbstractFile类型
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
