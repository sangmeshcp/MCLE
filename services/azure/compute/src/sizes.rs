//! A representative subset of VM sizes: name, vCPUs, memory in MB, data disks it takes.

pub const SIZES: &[(&str, u32, u32, u32)] = &[
    ("Standard_B1s", 1, 1024, 2),
    ("Standard_B1ms", 1, 2048, 2),
    ("Standard_B2s", 2, 4096, 4),
    ("Standard_B2ms", 2, 8192, 4),
    ("Standard_B4ms", 4, 16384, 8),
    ("Standard_DS1_v2", 1, 3584, 4),
    ("Standard_DS2_v2", 2, 7168, 8),
    ("Standard_D2s_v3", 2, 8192, 4),
    ("Standard_D4s_v3", 4, 16384, 8),
    ("Standard_D2s_v5", 2, 8192, 4),
    ("Standard_D4s_v5", 4, 16384, 8),
    ("Standard_D8s_v5", 8, 32768, 16),
    ("Standard_E2s_v5", 2, 16384, 4),
    ("Standard_E4s_v5", 4, 32768, 8),
    ("Standard_F2s_v2", 2, 4096, 4),
    ("Standard_F4s_v2", 4, 8192, 8),
];

pub fn max_data_disks(size: &str) -> Option<u32> {
    SIZES
        .iter()
        .find(|(n, ..)| n.eq_ignore_ascii_case(size))
        .map(|s| s.3)
}
