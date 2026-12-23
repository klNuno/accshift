//! Apps installed as packages (MSIX), most of them from the Microsoft Store.
//!
//! Their folder carries their version, and the user cannot list the folder it
//! is in: only Windows says where the installed one is.

use std::path::PathBuf;
use std::process::Command;
use windows_sys::core::{PCWSTR, PWSTR};
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::Storage::Packaging::Appx::{
    ClosePackageInfo, GetPackageApplicationIds, GetPackagePathByFullName,
    GetPackagesByPackageFamily, OpenPackageInfoByFullName,
};

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// # Safety
/// `text` must be null or point to a string that ends with a zero.
unsafe fn text_at(text: PCWSTR) -> String {
    if text.is_null() {
        return String::new();
    }
    // SAFETY: the caller vouches for the zero at the end.
    unsafe {
        let length = (0..).take_while(|at| *text.add(*at) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(text, length))
    }
}

/// The folders of the packages of `family` installed for the current user that
/// hold the application `application_id`. Empty when there is none.
pub fn package_folders(family: &str, application_id: &str) -> Vec<PathBuf> {
    let app = format!("{family}!{application_id}");
    full_names(family)
        .iter()
        .filter(|name| {
            application_ids(name)
                .iter()
                .any(|id| id.eq_ignore_ascii_case(&app))
        })
        .filter_map(|name| folder(name))
        .collect()
}

/// What opens an application of a package as the Start menu does. Its binary,
/// started alone, would run without the identity of its package, and so
/// without its data. The desktop's own `explorer.exe` starts it, so it is
/// nobody's child here. Nothing says whether it then opened.
pub fn package_command(app_user_model_id: &str) -> Command {
    let explorer = std::env::var_os("SystemRoot")
        .map(|windows| PathBuf::from(windows).join("explorer.exe"))
        .unwrap_or_else(|| "explorer.exe".into());
    let mut command = Command::new(explorer);
    command.arg(format!("shell:AppsFolder\\{app_user_model_id}"));
    command
}

fn full_names(family: &str) -> Vec<String> {
    let family = wide(family);
    let (mut count, mut length) = (0, 0);
    // SAFETY: both calls get the sizes of the buffers they fill, and the names
    // point into `buffer`, which outlives their reading.
    unsafe {
        GetPackagesByPackageFamily(
            family.as_ptr(),
            &mut count,
            std::ptr::null_mut(),
            &mut length,
            std::ptr::null_mut(),
        );
        let mut names: Vec<PWSTR> = vec![std::ptr::null_mut(); count as usize];
        let mut buffer = vec![0u16; length as usize];
        if count == 0
            || GetPackagesByPackageFamily(
                family.as_ptr(),
                &mut count,
                names.as_mut_ptr(),
                &mut length,
                buffer.as_mut_ptr(),
            ) != ERROR_SUCCESS
        {
            return Vec::new();
        }
        names
            .into_iter()
            .take(count as usize)
            .map(|name| text_at(name))
            .collect()
    }
}

fn folder(full_name: &str) -> Option<PathBuf> {
    let full_name = wide(full_name);
    let mut length = 0;
    // SAFETY: the second call gets the size of the buffer it fills.
    unsafe {
        GetPackagePathByFullName(full_name.as_ptr(), &mut length, std::ptr::null_mut());
        let mut path = vec![0u16; length as usize];
        (length > 0
            && GetPackagePathByFullName(full_name.as_ptr(), &mut length, path.as_mut_ptr())
                == ERROR_SUCCESS)
            .then(|| PathBuf::from(text_at(path.as_ptr())))
    }
}

/// The applications of a package, by the name Windows starts them under.
fn application_ids(full_name: &str) -> Vec<String> {
    let full_name = wide(full_name);
    let mut package = std::ptr::null_mut();
    // SAFETY: the package is closed once, the buffer is aligned for the
    // pointers Windows puts at its start and has the size it asked for, and
    // the ids they lead to are in the same buffer.
    unsafe {
        if OpenPackageInfoByFullName(full_name.as_ptr(), 0, &mut package) != ERROR_SUCCESS {
            return Vec::new();
        }
        let (mut length, mut count) = (0, 0);
        GetPackageApplicationIds(package, &mut length, std::ptr::null_mut(), &mut count);
        let mut buffer = vec![0usize; (length as usize).div_ceil(size_of::<usize>())];
        let read =
            GetPackageApplicationIds(package, &mut length, buffer.as_mut_ptr().cast(), &mut count);
        ClosePackageInfo(package);
        if length == 0 || read != ERROR_SUCCESS {
            return Vec::new();
        }
        let ids = buffer.as_ptr().cast::<PCWSTR>();
        (0..count as usize)
            .map(|at| text_at(*ids.add(at)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_family_nobody_installed_has_no_folder() {
        assert!(package_folders("Accshift.Absent_0123456789abc", "App").is_empty());
        assert!(package_folders("not a family", "App").is_empty());
    }

    // The Settings app, a package of every Windows with a desktop. A session
    // that never had one has no package at all.
    #[test]
    fn an_installed_package_is_found_by_its_family_and_its_application() {
        const FAMILY: &str = "windows.immersivecontrolpanel_cw5n1h2txyewy";
        if full_names(FAMILY).is_empty() {
            return;
        }
        let found = package_folders(FAMILY, "microsoft.windows.immersivecontrolpanel");
        assert!(found[0].join("SystemSettings.exe").is_file(), "{found:?}");
        assert!(package_folders(FAMILY, "NotThere").is_empty());
    }

    #[test]
    fn an_application_is_opened_by_its_name_and_not_by_its_binary() {
        let command = package_command("Demo.App_0123456789abc!App");
        assert!(command
            .get_program()
            .to_string_lossy()
            .ends_with("explorer.exe"));
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            ["shell:AppsFolder\\Demo.App_0123456789abc!App"]
        );
    }
}
