//! Native RAW folder/file open dialog.
//!
//! On Windows, `IFileOpenDialog` with `FOS_PICKFOLDERS` unconditionally hides all files,
//! whereas standard `FOS_FILEMUSTEXIST` requires selecting a file for the standard **Open**
//! button (while preserving native Explorer subfolder navigation). To satisfy both — showing
//! RAW photos in the folder AND allowing the user to load the current folder directly — we
//! configure `IFileOpenDialog` with `FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_FILEMUSTEXIST`
//! (without `FOS_PICKFOLDERS`), add a native **"Open This Folder"** push button via
//! `IFileDialogCustomize`, and handle folder changes and clicks via `IFileDialogEvents` and
//! `IFileDialogControlEvents`.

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

/// Resolve the dialog's `(custom_folder, result_path, current_folder)` outputs into a target
/// folder and optional initially-selected RAW file.
///
/// - Priority 1: `custom_folder` (captured from the **"Open This Folder"** button) if it points
///   to an existing directory — loads that directory directly (`selected_file: None`).
/// - Priority 2: `result_path` if it points to an existing file — loads its parent folder (or
///   `current_folder` if valid) and selects that file.
/// - Priority 3: `result_path` if it points to an existing directory — loads that directory
///   directly (`selected_file: None`).
/// - Otherwise returns `None`.
#[cfg_attr(not(windows), allow(dead_code))]
fn resolve_open_dialog_result(
    custom_folder: Option<&Path>,
    result_path: Option<&Path>,
    current_folder: Option<&Path>,
) -> Option<OpenRawSelection> {
    if let Some(dir) = custom_folder.filter(|d| d.is_dir()) {
        return Some(OpenRawSelection {
            folder: dir.to_path_buf(),
            selected_file: None,
        });
    }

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
    use std::sync::{Arc, Mutex};
    use windows::core::{implement, w, Error, Interface, PCWSTR, Result};
    use windows::Win32::Foundation::{BOOL, ERROR_CANCELLED, E_NOTIMPL, S_OK};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{
        FileOpenDialog, IFileDialog, IFileDialogControlEvents, IFileDialogControlEvents_Impl,
        IFileDialogCustomize, IFileDialogEvents, IFileDialogEvents_Impl, IFileOpenDialog,
        IShellItem, SHCreateItemFromParsingName, CDCS_ENABLEDVISIBLE, CDCS_VISIBLE,
        FDE_OVERWRITE_RESPONSE, FDE_SHAREVIOLATION_RESPONSE, FOS_FILEMUSTEXIST,
        FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, SIGDN_FILESYSPATH,
    };

    /// Control ID for the custom **"Open This Folder"** push button added via
    /// `IFileDialogCustomize`.
    const OPEN_THIS_FOLDER_BTN_ID: u32 = 1001;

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

    #[implement(IFileDialogEvents, IFileDialogControlEvents)]
    struct FolderOrFileEvents {
        picked_folder: Arc<Mutex<Option<PathBuf>>>,
    }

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
                    let is_fs_dir = dialog
                        .GetFolder()
                        .ok()
                        .and_then(|item| shell_item_to_path(&item))
                        .is_some_and(|p| p.is_dir());
                    if let Ok(customize) = dialog.cast::<IFileDialogCustomize>() {
                        let state = if is_fs_dir {
                            CDCS_ENABLEDVISIBLE
                        } else {
                            CDCS_VISIBLE
                        };
                        let _ = customize.SetControlState(OPEN_THIS_FOLDER_BTN_ID, state);
                    }
                }
            }
            Ok(())
        }

        fn OnSelectionChange(&self, _pfd: Option<&IFileDialog>) -> Result<()> {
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

    impl IFileDialogControlEvents_Impl for FolderOrFileEvents_Impl {
        fn OnItemSelected(
            &self,
            _pfdc: Option<&IFileDialogCustomize>,
            _dwidctl: u32,
            _dwiditem: u32,
        ) -> Result<()> {
            Ok(())
        }

        fn OnButtonClicked(
            &self,
            pfdc: Option<&IFileDialogCustomize>,
            dwidctl: u32,
        ) -> Result<()> {
            if dwidctl == OPEN_THIS_FOLDER_BTN_ID {
                if let Some(customize) = pfdc {
                    if let Ok(dialog) = customize.cast::<IFileDialog>() {
                        unsafe {
                            let folder = dialog
                                .GetFolder()
                                .ok()
                                .and_then(|item| shell_item_to_path(&item))
                                .filter(|p| p.is_dir());
                            if let Some(dir) = folder {
                                if let Ok(mut guard) = self.picked_folder.lock() {
                                    *guard = Some(dir);
                                }
                                if dialog.Close(S_OK).is_err() {
                                    if let Ok(mut guard) = self.picked_folder.lock() {
                                        *guard = None;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Ok(())
        }

        fn OnCheckButtonToggled(
            &self,
            _pfdc: Option<&IFileDialogCustomize>,
            _dwidctl: u32,
            _bchecked: BOOL,
        ) -> Result<()> {
            Ok(())
        }

        fn OnControlActivating(
            &self,
            _pfdc: Option<&IFileDialogCustomize>,
            _dwidctl: u32,
        ) -> Result<()> {
            Ok(())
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
            // Keep FOS_FILEMUSTEXIST so native Explorer subfolder navigation and file selection
            // work cleanly, while the custom "Open This Folder" button loads the current folder.
            let mut opts = dialog.GetOptions()?;
            opts |= FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_FILEMUSTEXIST;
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

            let customize: IFileDialogCustomize = dialog.cast()?;
            customize.AddPushButton(OPEN_THIS_FOLDER_BTN_ID, w!("Open This Folder"))?;

            if let Some(dir) = initial_dir.filter(|d| d.is_dir()) {
                let wide = to_wide_null(dir.as_os_str());
                if let Ok(folder_item) =
                    SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wide.as_ptr()), None)
                {
                    let _ = dialog.SetFolder(&folder_item);
                }
            }

            let picked_folder: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
            let events: IFileDialogEvents = FolderOrFileEvents {
                picked_folder: Arc::clone(&picked_folder),
            }
            .into();
            let cookie = dialog.Advise(&events)?;

            let owner = GetActiveWindow();
            let show_res = dialog.Show(owner);
            let _ = dialog.Unadvise(cookie);

            let custom_folder = picked_folder
                .lock()
                .ok()
                .and_then(|mut guard| guard.take());

            match show_res {
                Ok(()) => {
                    if custom_folder.is_some() {
                        Ok(resolve_open_dialog_result(
                            custom_folder.as_deref(),
                            None,
                            None,
                        ))
                    } else {
                        let result_path = dialog
                            .GetResult()
                            .ok()
                            .and_then(|item| shell_item_to_path(&item));
                        let current_folder = dialog
                            .GetFolder()
                            .ok()
                            .and_then(|item| shell_item_to_path(&item));
                        Ok(resolve_open_dialog_result(
                            None,
                            result_path.as_deref(),
                            current_folder.as_deref(),
                        ))
                    }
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
    fn resolve_open_dialog_custom_folder_takes_precedence() {
        let custom_dir = make_temp_dir("custom_btn");
        let other_dir = make_temp_dir("other_dir");
        let raw_file = other_dir.join("_BWD1286.NEF");
        fs::write(&raw_file, b"stub").unwrap();

        let sel_direct = resolve_open_dialog_result(Some(&custom_dir), None, None).unwrap();
        assert_eq!(sel_direct.folder, custom_dir);
        assert_eq!(sel_direct.selected_file, None);

        let sel_precedence =
            resolve_open_dialog_result(Some(&custom_dir), Some(&raw_file), Some(&other_dir))
                .unwrap();
        assert_eq!(sel_precedence.folder, custom_dir);
        assert_eq!(sel_precedence.selected_file, None);

        let _ = fs::remove_dir_all(&custom_dir);
        let _ = fs::remove_dir_all(&other_dir);
    }

    #[test]
    fn resolve_open_dialog_nonexistent_custom_folder_falls_through_or_returns_none() {
        let dir = make_temp_dir("missing_custom");
        let missing = dir.join("does_not_exist");
        let raw_file = dir.join("_BWD1287.NEF");
        fs::write(&raw_file, b"stub").unwrap();

        // Without a valid result_path, non-existent custom_folder returns None (no sentinel fallback).
        assert_eq!(
            resolve_open_dialog_result(Some(&missing), None, Some(&dir)),
            None
        );

        // With an existing result file, falls through to Priority 2.
        let sel = resolve_open_dialog_result(Some(&missing), Some(&raw_file), Some(&dir)).unwrap();
        assert_eq!(sel.folder, dir);
        assert_eq!(sel.selected_file, Some(raw_file.clone()));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_open_dialog_selects_existing_file_and_parent_folder() {
        let dir = make_temp_dir("file");
        let raw_file = dir.join("_BWD1286.NEF");
        fs::write(&raw_file, b"stub").unwrap();

        let sel = resolve_open_dialog_result(None, Some(&raw_file), Some(&dir)).unwrap();
        assert_eq!(sel.folder, dir);
        assert_eq!(sel.selected_file, Some(raw_file.clone()));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_open_dialog_directory_result_loads_directory_directly() {
        let dir = make_temp_dir("dir");
        let sel = resolve_open_dialog_result(None, Some(&dir), None).unwrap();
        assert_eq!(sel.folder, dir);
        assert_eq!(sel.selected_file, None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_open_dialog_none_returns_none() {
        assert_eq!(resolve_open_dialog_result(None, None, None), None);
    }
}
