//! UI panels. Each module owns one region of the window and reads the shared
//! application state; composition happens in `app.rs`.

use diskhash_core::device::DeviceSnapshot;

use crate::widgets::Tone;

pub(crate) mod details;
pub(crate) mod disk_list;
pub(crate) mod result;
pub(crate) mod settings;
pub(crate) mod task;
pub(crate) mod tasks;
pub(crate) mod top_bar;

/// Width the main content (disk list, details, algorithms) is laid out for.
/// The window is this plus the task list column.
///
/// 340 for the disk list, 16 plus 16 for the central margins, 16 plus 16 for
/// the card margins and 676 for the card content. The seven algorithm
/// checkboxes measure 559pt at the current fonts, so this leaves room for the
/// device fields and the partition cards without the long empty run a wider
/// body produces.
pub(crate) const MAIN_WIDTH: f32 = 1080.0;

/// Role badges for a disk, in display order. A plain data disk gets none.
///
/// `encrypted` is supplied by the caller because it comes from the partition
/// probe rather than from the device snapshot.
pub(crate) fn disk_badges(disk: &DeviceSnapshot, encrypted: bool) -> Vec<(&'static str, Tone)> {
    let mut badges = Vec::new();
    if disk.is_system_disk == Some(true) {
        badges.push(("系统盘", Tone::Warn));
    }
    if disk.removable == Some(true) {
        badges.push(("可移动磁盘", Tone::Neutral));
    }
    if is_virtual(disk) {
        badges.push(("虚拟磁盘", Tone::Neutral));
    }
    if encrypted {
        badges.push(("加密磁盘", Tone::Info));
    }
    badges
}

/// A virtual disk: either the bus type reported by the storage stack, or a
/// vendor / model string that names a hypervisor disk.
fn is_virtual(disk: &DeviceSnapshot) -> bool {
    const BUS_TYPES: [&str; 3] = ["Virtual", "File Backed Virtual", "Storage Spaces"];
    const KEYWORDS: [&str; 10] = [
        "virtual",
        "vbox",
        "vmware",
        "qemu",
        "kvm",
        "xen",
        "hyper-v",
        "parallels",
        "bochs",
        "vhd",
    ];

    if let Some(bus) = disk.bus_type.as_deref() {
        if BUS_TYPES
            .iter()
            .any(|known| bus.eq_ignore_ascii_case(known))
        {
            return true;
        }
    }
    let haystack = format!(
        "{} {}",
        disk.vendor.as_deref().unwrap_or_default(),
        disk.model.as_deref().unwrap_or_default()
    )
    .to_lowercase();
    KEYWORDS.iter().any(|keyword| haystack.contains(keyword))
}
