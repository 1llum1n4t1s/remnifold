use anyhow::{Result, ensure};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub(crate) fn path_equal(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        // GetFinalPathNameByHandle がUnicodeケース差や8.3名を実在パスへ正規化する。
        if let (Ok(left), Ok(right)) = (fs::canonicalize(a), fs::canonicalize(b)) {
            if left == right {
                return true;
            }
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(left), Ok(right)) = (fs::metadata(a), fs::metadata(b)) {
            if left.dev() == right.dev() && left.ino() == right.ino() {
                return true;
            }
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let left: Vec<u16> = a.as_os_str().encode_wide().collect();
        let right: Vec<u16> = b.as_os_str().encode_wide().collect();
        if left.len() > i32::MAX as usize || right.len() > i32::MAX as usize {
            return false;
        }
        unsafe {
            windows_sys::Win32::Globalization::CompareStringOrdinal(
                left.as_ptr(),
                left.len() as i32,
                right.as_ptr(),
                right.len() as i32,
                1,
            ) == windows_sys::Win32::Globalization::CSTR_EQUAL
        }
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}
pub(crate) fn within(parent: &Path, child: &Path) -> bool {
    child
        .ancestors()
        .any(|ancestor| path_equal(parent, ancestor))
}
// 未作成の末尾だけを保存し、存在する最長 prefix の実体を解決する。
pub(crate) fn physical_path(path: &Path) -> Result<PathBuf> {
    let mut existing = path.to_path_buf();
    let mut missing = Vec::new();
    loop {
        match fs::symlink_metadata(&existing) {
            Ok(_) => {
                let mut resolved = fs::canonicalize(&existing)?;
                for name in missing.iter().rev() {
                    resolved.push(name);
                }
                return Ok(resolved);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                missing.push(
                    existing
                        .file_name()
                        .ok_or_else(|| anyhow::anyhow!("INVALID_WORK_ROOT"))?
                        .to_os_string(),
                );
                ensure!(existing.pop(), "INVALID_WORK_ROOT");
            }
            Err(error) => return Err(error.into()),
        }
    }
}
// 開発ツール（dev）の公開処理とテストが使う。
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn isolated_physical_roots(source: &Path, work: &Path, codex_home: &Path) -> Result<()> {
    let source = physical_path(source)?;
    let work = physical_path(work)?;
    let codex = physical_path(codex_home)?;
    for (left, right) in [(&source, &work), (&source, &codex), (&work, &codex)] {
        ensure!(
            !within(left, right) && !within(right, left),
            "INVALID_WORK_ROOT"
        );
    }
    Ok(())
}
/// 作業ルートが Remnifold 自身の設定・状態フォルダ（crate::paths）と重ならないことを確かめる。
/// 接続設定（API キーを含む）や capture/recall 状態を、作業ルートの清掃や展開で巻き込まないため。
pub(crate) fn isolated_from_remnifold_roots(work: &Path) -> Result<()> {
    let work = physical_path(work)?;
    let roots = crate::paths::Roots::current();
    for root in [&roots.config, &roots.state] {
        let root = physical_path(root)?;
        ensure!(
            !within(&root, &work) && !within(&work, &root),
            "INVALID_WORK_ROOT"
        );
    }
    Ok(())
}
pub(crate) fn no_links(path: &Path, missing: bool) -> Result<()> {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component);
        #[cfg(windows)]
        if matches!(component, std::path::Component::Prefix(_)) {
            // `\\?\C:` 単独は照会可能なディレクトリではない。RootDir 結合後に検査する。
            ensure!(
                path.is_absolute()
                    && matches!(
                        path.components().nth(1),
                        Some(std::path::Component::RootDir)
                    ),
                "INVALID_PATH"
            );
            continue;
        }
        match fs::symlink_metadata(&current) {
            Ok(info) => {
                ensure!(!info.file_type().is_symlink(), "LINK_PATH_REJECTED");
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    ensure!(info.file_attributes() & 0x400 == 0, "LINK_PATH_REJECTED");
                }
            }
            Err(error) if missing && error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::updater::test_links::directory_link;

    fn fixture() -> PathBuf {
        let root = physical_path(&std::env::temp_dir())
            .unwrap()
            .join(format!("remnifold-path-safety-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        root
    }

    fn finish(root: PathBuf) {
        if std::env::var("REMNIFOLD_KEEP_TEST_STATE").as_deref() == Ok("1") {
            eprintln!("retained path-safety fixture: {}", root.display());
        } else {
            fs::remove_dir_all(root).unwrap();
        }
    }

    mod path_equal {
        use super::*;

        #[test]
        fn the_same_and_different_paths() {
            let root = fixture();
            fs::create_dir(root.join("a")).unwrap();
            fs::create_dir(root.join("b")).unwrap();
            assert!(path_equal(&root.join("a"), &root.join("a")));
            assert!(!path_equal(&root.join("a"), &root.join("b")));
            assert!(path_equal(&root.join("missing"), &root.join("missing")));
            assert!(!path_equal(&root.join("missing"), &root.join("other")));
            finish(root);
        }

        #[test]
        fn an_alias_of_an_existing_directory_is_equal() {
            let root = fixture();
            fs::create_dir(root.join("real")).unwrap();
            directory_link(&root.join("real"), &root.join("alias")).unwrap();
            assert!(path_equal(&root.join("real"), &root.join("alias")));
            finish(root);
        }

        #[cfg(windows)]
        #[test]
        fn windows_ignores_case_for_existing_and_missing_paths() {
            let root = fixture();
            fs::create_dir(root.join("Real")).unwrap();
            assert!(path_equal(&root.join("Real"), &root.join("rEAL")));
            assert!(path_equal(&root.join("Ä/x"), &root.join("ä/X")));
            finish(root);
        }

        #[cfg(not(windows))]
        #[test]
        fn other_systems_compare_missing_paths_exactly() {
            let root = fixture();
            assert!(!path_equal(&root.join("Missing"), &root.join("missing")));
            finish(root);
        }
    }

    mod physical_path {
        use super::*;

        #[test]
        fn an_existing_path_resolves_to_its_real_location() {
            let root = fixture();
            fs::create_dir(root.join("real")).unwrap();
            directory_link(&root.join("real"), &root.join("alias")).unwrap();
            let resolved = physical_path(&root.join("alias")).unwrap();
            assert!(path_equal(&resolved, &root.join("real")));
            assert_ne!(resolved, root.join("alias"));
            finish(root);
        }

        #[test]
        fn missing_trailing_names_are_kept_in_order_behind_the_real_prefix() {
            let root = fixture();
            fs::create_dir(root.join("real")).unwrap();
            directory_link(&root.join("real"), &root.join("alias")).unwrap();
            let resolved = physical_path(&root.join("alias/one/two")).unwrap();
            let real = physical_path(&root.join("real")).unwrap();
            assert_eq!(resolved, real.join("one").join("two"));
            assert!(!root.join("real/one").exists());
            finish(root);
        }

        #[test]
        fn an_empty_path_has_no_existing_prefix() {
            let error = physical_path(Path::new("")).unwrap_err();
            assert_eq!(error.to_string(), "INVALID_WORK_ROOT");
        }
    }

    mod no_links {
        use super::*;

        #[test]
        fn plain_existing_directories_and_files_are_accepted() {
            let root = fixture();
            fs::write(root.join("file"), b"x").unwrap();
            assert!(no_links(&root, false).is_ok());
            assert!(no_links(&root.join("file"), false).is_ok());
            finish(root);
        }

        #[test]
        fn a_missing_path_is_accepted_only_when_allowed() {
            let root = fixture();
            let missing = root.join("not/created");
            assert!(no_links(&missing, true).is_ok());
            let error = no_links(&missing, false).unwrap_err();
            let not_found = error.downcast_ref::<std::io::Error>().unwrap();
            assert_eq!(not_found.kind(), std::io::ErrorKind::NotFound);
            finish(root);
        }

        #[test]
        fn a_link_as_the_path_or_as_an_ancestor_is_rejected() {
            let root = fixture();
            fs::create_dir(root.join("real")).unwrap();
            fs::create_dir(root.join("real/child")).unwrap();
            directory_link(&root.join("real"), &root.join("alias")).unwrap();
            for path in [root.join("alias"), root.join("alias/child")] {
                for missing in [false, true] {
                    let error = no_links(&path, missing).unwrap_err();
                    assert_eq!(error.to_string(), "LINK_PATH_REJECTED");
                }
            }
            finish(root);
        }

        #[cfg(windows)]
        #[test]
        fn a_drive_prefix_without_a_root_is_invalid() {
            let error = no_links(Path::new("C:relative"), true).unwrap_err();
            assert_eq!(error.to_string(), "INVALID_PATH");
        }
    }
}
