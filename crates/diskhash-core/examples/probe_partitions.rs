use diskhash_core::device::{enumerate_devices, enumerate_partitions};

fn main() {
    for disk in enumerate_devices().expect("enumerate devices") {
        println!(
            "PhysicalDrive{} {} size={}",
            disk.device_number,
            disk.display_model(),
            disk.size_bytes
        );
        match enumerate_partitions(disk.device_number) {
            Ok(partitions) => {
                for partition in partitions {
                    println!(
                        "  index={} offset={} length={} letter={:?} type={:?} fs={:?} enc={:?} system={} boot={}",
                        partition.index,
                        partition.offset_bytes,
                        partition.length_bytes,
                        partition.drive_letter,
                        partition.partition_type,
                        partition.file_system,
                        partition.encryption,
                        partition.is_system,
                        partition.is_boot
                    );
                }
            }
            Err(error) => println!("  partition query failed: {error}"),
        }
    }
}
