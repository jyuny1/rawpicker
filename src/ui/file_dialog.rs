//! Native RAW folder/file open dialog.
//!
//! On Windows, `IFileOpenDialog` with `FOS_PICKFOLDERS` unconditionally hides all files,
//! whereas standard `FOS_FILEMUSTEXIST` forces selecting a file before clicking Open.
//! To satisfy both — showing RAW photos in the folder AND allowing the user to click
//! **Open** directly to load the whole folder without picking a file — we configure
//! `IFileOpenDialog` without `FOS_PICKFOLDERS`, clear `FOS_FILEMUSTEXIST`, enable
//! `FOS_NOVALIDATE`, and maintain a placeholder filename via `IFileDialogEvents`.

use std::path::{Path, PathBuf};

/// Resolved result of opening a RAW folder or file via the native dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenRawSelection {
    pub folder: PathBuf,
    pub selected_file: Option<PathBuf>,
}

/// Extract the parent directory of a picked file (rejecting bare filenames or root paths).
pub fn folder_from_picked_file(picked: &Path) -> Option<PathBuf> {
    picked
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
}

/// Resolve the dialog's `(result_path, current_folder)` pair into a target folder and
/// optional initially-selected RAW file.
///
/// - If `result_path` points to an existing file, loads its parent folder and selects that file.
/// - If `result_path` points to an existing directory, loads that directory directly.
/// - Otherwise (e.g. sentinel placeholder when user clicked Open without selecting a file),
///   loads `current_folder` (or falls back to `result_path`'s parent directory if it exists).
#[cfg_attr(not(windows), allow(dead_code))]
fn resolve_open_dialog_result(
    result_path: Option<&Path>,
    current_folder: Option<&Path>,
) -> Option<OpenRawSelection> {
    if let Some(res) = result_path {
        if res.is_file() {
            let folder = folder_from_picked_file(res)
                .or_else(|| current_folder.filter(|d| d.is_dir()).map(Path::to_path_buf))?;
            return Some(OpenRawSelection {
                folder,
                selected_file: Some(res.to_path_buf()),
            });
        }
        if res.is_dir() {
            return Some(OpenRawSelection {
                folder: res.to_path_buf(),
                selected_file: None,
            });
        }
    }

    if let Some(dir) = current_folder.filter(|d| d.is_dir()) {
        return Some(OpenRawSelection {
            folder: dir.to_path_buf(),
            selected_file: None,
        });
    }

    if let Some(res) = result_path {
        if let Some(parent) = folder_from_picked_file(res).filter(|p| p.is_dir()) {
            return Some(OpenRawSelection {
                folder: parent,
                selected_file: None,
            });
        }
    }

    None
}

/// Open the native dialog to load a RAW folder (or a specific RAW file inside it).
pub fn pick_raw_folder_or_file(initial_dir: Option<&Path>) -> Option<OpenRawSelection> {
    #[cfg(windows)]
    {
        match win32::pick_raw_folder_or_file_win32(initial_dir) {
            Ok(selection) => return selection,
            Err(_) => {
                // Fall back to rfd if COM dialog initialization fails unexpectedly.
                return pick_raw_folder_or_file_rfd(initial_dir);
            }
        }
    }

    #[cfg(not(windows))]
    {
        pick_raw_folder_or_file_rfd(initial_dir)
    }
}

fn pick_raw_folder_or_file_rfd(initial_dir: Option<&Path>) -> Option<OpenRawSelection> {
    let mut dialog = rfd::FileDialog::new().set_title("Open RAW Folder or File");
    #[cfg(windows)]
    {
        dialog = dialog.add_filter("RAW Images", &["nef", "arw", "cr2", "cr3", "orf"]);
    }
    #[cfg(not(windows))]
    {
        dialog = dialog.add_filter(
            "RAW Images",
            &[
                "nef", "NEF", "arw", "ARW", "cr2", "CR2", "cr3", "CR3", "orf", "ORF",
            ],
        );
    }
    dialog = dialog.add_filter("All Files", &["*"]);
    if let Some(cur) = initial_dir {
        dialog = dialog.set_directory(cur);
    }
    let picked = dialog.pick_file()?;
    let folder = folder_from_picked_file(&picked)?;
    Some(OpenRawSelection {
        folder,
        selected_file: Some(picked),
    })
}

#[cfg(windows)]
mod win32 {
    use super::{resolve_open_dialog_result, OpenRawSelection};
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use windows::core::{implement, w, Error, PCWSTR, Result};
    use windows::Win32::Foundation::{ERROR_CANCELLED, E_NOTIMPL};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{
        FileOpenDialog, IFileDialog, IFileDialogEvents, IFileDialogEvents_Impl, IFileOpenDialog,
        IShellItem, SHCreateItemFromParsingName, FDE_OVERWRITE_RESPONSE,
        FDE_SHAREVIOLATION_RESPONSE, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_NOVALIDATE,
        FOS_PATHMUSTEXIST, SIGDN_FILESYSPATH,
    };

    /// Placeholder text pre-filled in the File Name edit box so clicking **Open**
    /// inside any folder immediately loads that folder without forcing a file pick.
    const FOLDER_SENTINEL: PCWSTR = w!("Current Folder");

    struct ComGuard {
        should_uninit: bool,
    }

    impl ComGuard {
        unsafe fn init_sta() -> Self {
            let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
            // Both S_OK and S_FALSE require a matching CoUninitialize; RPC_E_CHANGED_MODE does not.
            Self {
                should_uninit: hr.is_ok(),
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.should_uninit {
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    #[implement(IFileDialogEvents)]
    struct FolderOrFileEvents;

    impl IFileDialogEvents_Impl for FolderOrFileEvents_Impl {
        fn OnFileOk(&self, _pfd: Option<&IFileDialog>) -> Result<()> {
            Ok(())
        }

        fn OnFolderChanging(
            &self,
            _pfd: Option<&IFileDialog>,
            _psifolder: Option<&IShellItem>,
        ) -> Result<()> {
            Ok(())
        }

        fn OnFolderChange(&self, pfd: Option<&IFileDialog>) -> Result<()> {
            if let Some(dialog) = pfd {
                unsafe {
                    let _ = dialog.SetFileName(FOLDER_SENTINEL);
                }
            }
            Ok(())
        }

        fn OnSelectionChange(&self, pfd: Option<&IFileDialog>) -> Result<()> {
            if let Some(dialog) = pfd {
                unsafe {
                    // Only restore the sentinel when nothing is selected in the view.
                    // Leaving it untouched while a subfolder is highlighted preserves standard
                    // Explorer navigation (single-click subfolder + Open enters the subfolder);
                    // selecting a RAW file lets Windows fill its filename normally.
                    if dialog.GetCurrentSelection().is_err() {
                        let _ = dialog.SetFileName(FOLDER_SENTINEL);
                    }
                }
            }
            Ok(())
        }

        fn OnShareViolation(
            &self,
            _pfd: Option<&IFileDialog>,
            _psi: Option<&IShellItem>,
        ) -> Result<FDE_SHAREVIOLATION_RESPONSE> {
            Err(Error::from(E_NOTIMPL))
        }

        fn OnTypeChange(&self, _pfd: Option<&IFileDialog>) -> Result<()> {
            Ok(())
        }

        fn OnOverwrite(
            &self,
            _pfd: Option<&IFileDialog>,
            _psi: Option<&IShellItem>,
        ) -> Result<FDE_OVERWRITE_RESPONSE> {
            Err(Error::from(E_NOTIMPL))
        }
    }

    unsafe fn shell_item_to_path(item: &IShellItem) -> Option<PathBuf> {
        let raw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = raw.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(raw.0 as _));
        path
    }

    fn to_wide_null(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    pub fn pick_raw_folder_or_file_win32(
        initial_dir: Option<&Path>,
    ) -> Result<Option<OpenRawSelection>> {
        unsafe {
            let _com = ComGuard::init_sta();

            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;

            // Omit FOS_PICKFOLDERS so RAW files remain visible and filterable.
            // Clear FOS_FILEMUSTEXIST + enable FOS_NOVALIDATE so the sentinel passes Open.
            let mut opts = dialog.GetOptions()?;
            opts &= !FOS_FILEMUSTEXIST;
            opts |= FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_NOVALIDATE;
            dialog.SetOptions(opts)?;

            dialog.SetTitle(w!("Open RAW Folder or File"))?;

            let filters = [
                COMDLG_FILTERSPEC {
                    pszName: w!("RAW Images (*.nef; *.arw; *.cr2; *.cr3; *.orf)"),
                    pszSpec: w!("*.nef;*.arw;*.cr2;*.cr3;*.orf"),
                },
                COMDLG_FILTERSPEC {
                    pszName: w!("All Files (*.*)"),
                    pszSpec: w!("*.*"),
                },
            ];
            dialog.SetFileTypes(&filters)?;
            dialog.SetFileTypeIndex(1)?;

            if let Some(dir) = initial_dir.filter(|d| d.is_dir()) {
                let wide = to_wide_null(dir.as_os_str());
                if let Ok(folder_item) =
                    SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wide.as_ptr()), None)
                {
                    let _ = dialog.SetFolder(&folder_item);
                }
            }

            let _ = dialog.SetFileName(FOLDER_SENTINEL);

            let events: IFileDialogEvents = FolderOrFileEvents.into();
            let cookie = dialog.Advise(&events)?;

            let owner = GetActiveWindow();
            let show_res = dialog.Show(owner);
            let _ = dialog.Unadvise(cookie);

            match show_res {
                Ok(()) => {
                    let result_path = dialog
                        .GetResult()
                        .ok()
                        .and_then(|item| shell_item_to_path(&item));
                    let current_folder = dialog
                        .GetFolder()
                        .ok()
                        .and_then(|item| shell_item_to_path(&item));
                    Ok(resolve_open_dialog_result(
                        result_path.as_deref(),
                        current_folder.as_deref(),
                    ))
                }
                Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => Ok(None),
                Err(e) => Err(e),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "rawpicker_dialog_test_{tag}_{}_{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn folder_from_picked_file_returns_parent() {
        let valid = Path::new("/tmp/raws/DSC_0001.NEF");
        assert_eq!(
            folder_from_picked_file(valid),
            Some(PathBuf::from("/tmp/raws"))
        );
        assert_eq!(folder_from_picked_file(Path::new("DSC_0001.NEF")), None);
        assert_eq!(folder_from_picked_file(Path::new("/")), None);
        assert_eq!(folder_from_picked_file(Path::new("")), None);
    }

    #[test]
    fn resolve_open_dialog_selects_existing_file_and_parent_folder() {
        let dir = make_temp_dir("file");
        let raw_file = dir.join("_BWD1286.NEF");
        fs::write(&raw_file, b"stub").unwrap();

        let sel = resolve_open_dialog_result(Some(&raw_file), Some(&dir)).unwrap();
        assert_eq!(sel.folder, dir);
        assert_eq!(sel.selected_file, Some(raw_file.clone()));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_open_dialog_sentinel_loads_current_folder_without_file() {
        let dir = make_temp_dir("sentinel");
        let sentinel_path = dir.join("Current Folder");

        let sel = resolve_open_dialog_result(Some(&sentinel_path), Some(&dir)).unwrap();
        assert_eq!(sel.folder, dir);
        assert_eq!(sel.selected_file, None);

        // Also works if GetFolder() was unavailable by falling back to sentinel's parent.
        let sel_fallback = resolve_open_dialog_result(Some(&sentinel_path), None).unwrap();
        assert_eq!(sel_fallback.folder, dir);
        assert_eq!(sel_fallback.selected_file, None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_open_dialog_directory_result_loads_directory_directly() {
        let dir = make_temp_dir("dir");
        let sel = resolve_open_dialog_result(Some(&dir), None).unwrap();
        assert_eq!(sel.folder, dir);
        assert_eq!(sel.selected_file, None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_open_dialog_none_returns_none() {
        assert_eq!(resolve_open_dialog_result(None, None), None);
    }
}
