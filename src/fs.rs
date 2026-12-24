use crate::info;
use crate::mutex::Mutex;
use crate::uefi::read_root_files;
use crate::uefi::EfiHandle;
use crate::uefi::EfiSystemTable;
use crate::uefi::RootFile;
use crate::warn;

static ROOT_FILES: Mutex<&'static [RootFile]> = Mutex::new(&[]);

/// Reads the files in the root directory of the boot volume with the
/// help of the firmware, and keeps them for root_files(). Call this
/// before the OS leaves the boot services: the firmware does not read
/// files after that. The OS still boots without the files.
pub fn init_root_files(
    image_handle: EfiHandle,
    efi_system_table: &EfiSystemTable,
) {
    match read_root_files(image_handle, efi_system_table) {
        Ok(files) => {
            for file in files {
                info!(
                    "root file: {} ({} bytes)",
                    file.name(),
                    file.data().len()
                );
            }
            *ROOT_FILES.lock() = files;
        }
        Err(e) => warn!("Failed to read the root files: {e}"),
    }
}

pub fn root_files() -> &'static [RootFile] {
    *ROOT_FILES.lock()
}

pub fn find_root_file(name: &str) -> Option<RootFile> {
    root_files()
        .iter()
        .find(|file| file.name() == name)
        .copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    // scripts/launch_qemu.sh puts default/hello.txt in the root
    // directory, and the OS itself at EFI/BOOT/BOOTX64.EFI.
    #[test_case]
    fn root_files_have_the_files_in_the_root_directory() {
        assert!(find_root_file("hello.txt").is_some());
        assert!(find_root_file("no_such_file.txt").is_none());
    }
    #[test_case]
    fn root_files_have_the_contents_of_the_files() {
        let hello = find_root_file("hello.txt").expect("hello.txt is there");
        assert_eq!(hello.data(), include_bytes!("../default/hello.txt"));
    }
    #[test_case]
    fn root_files_have_no_directories() {
        assert!(!root_files().is_empty());
        for file in root_files() {
            assert!(!file.name().eq_ignore_ascii_case("EFI"));
        }
    }
}
