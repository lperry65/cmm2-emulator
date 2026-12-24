//! What the real firmware tests share: finding the firmware, booting it, typing at it and
//! running it to a prompt.

// Each test file uses some of these and not others.
#![allow(dead_code)]

use cmm2_core::{Console, Cpu, Firmware, Stop};

pub fn firmware() -> Firmware {
    let path = std::env::var("CMM2_FIRMWARE")
        .expect("CMM2_FIRMWARE must be set to the path of CMM2_MMBasic_7.00.00b5.bin");
    Firmware::load(path).unwrap()
}

/// Runs in slices until the console output so far contains `text`, or `cap` instructions have
/// run. Returns the output so far.
pub fn run_to_text(cpu: &mut Cpu, console: &Console, text: &str, cap: u64) -> String {
    let limit = cpu.instruction_count() + cap;
    let mut output = String::new();
    while !output.contains(text) && cpu.instruction_count() < limit {
        let stop = cpu.run(1_000_000);
        assert!(!matches!(stop, Stop::Fault(_)), "{stop:?}");
        output.push_str(&String::from_utf8_lossy(&console.take_output()));
    }
    assert!(output.contains(text), "no {text:?} in {output:?}");
    output
}

/// Boots, answers the setup questions and runs through the reset to the second boot's prompt.
/// Returns the instruction count at the prompt.
pub fn boot_to_second_prompt(cpu: &mut Cpu, console: &Console) -> u64 {
    run_to_text(cpu, console, "Keyboard type", 300_000_000);
    console.push_input(b"1");
    run_to_text(cpu, console, "HH:MM:SS", 20_000_000);
    console.push_input(b"12:00:00\r");
    run_to_text(cpu, console, "DD/MM/YY", 20_000_000);
    console.push_input(b"12/11/26\r");
    while cpu.resets() == 0 {
        assert!(cpu.instruction_count() < 250_000_000, "no reset");
        let stop = cpu.run(1_000_000);
        assert!(!matches!(stop, Stop::Fault(_)), "{stop:?}");
        console.take_output();
    }
    run_to_text(cpu, console, "\r\n> ", 500_000_000);
    cpu.instruction_count()
}

// The text the firmware prints for one typed line: what lies between the echo of the line and
// the next prompt.
pub fn answer_to(cpu: &mut Cpu, console: &Console, line: &str) -> String {
    let (output, _) = type_keys(cpu, console, &format!("{line}\r"));
    output
        .strip_prefix(&format!("{line}\r\n"))
        .and_then(|rest| rest.strip_suffix("\r\n> "))
        .unwrap_or_else(|| panic!("{output:?}"))
        .to_string()
}

/// Types `keys` and runs to the next prompt. Returns everything the firmware printed on the
/// way, the echo of the keys included, and the instructions it took.
pub fn type_keys(cpu: &mut Cpu, console: &Console, keys: &str) -> (String, u64) {
    let start = cpu.instruction_count();
    console.push_input(keys.as_bytes());
    let mut output = String::new();
    while !output.ends_with("\r\n> ") {
        assert!(
            cpu.instruction_count() - start < 2_000_000_000,
            "{output:?}"
        );
        let stop = cpu.run(10_000);
        assert!(!matches!(stop, Stop::Fault(_)), "{stop:?}");
        output.push_str(&String::from_utf8_lossy(&console.take_output()));
    }
    let spent = cpu.instruction_count() - start;
    println!("{keys:?} -> {output:?} in {spent} instructions");
    (output, spent)
}

/// Runs in slices until `done` says so, or `cap` instructions have run. Returns everything the
/// console printed.
pub fn run_until(
    cpu: &mut Cpu,
    console: &Console,
    cap: u64,
    mut done: impl FnMut(&str) -> bool,
) -> String {
    let limit = cpu.instruction_count() + cap;
    let mut output = String::new();
    while !done(&output) && cpu.instruction_count() < limit {
        let stop = cpu.run(10_000);
        assert!(!matches!(stop, Stop::Fault(_)), "{stop:?}");
        output.push_str(&String::from_utf8_lossy(&console.take_output()));
    }
    assert!(done(&output), "{output:?}");
    output
}

/// Types each line of BASIC in turn, to its prompt. CLS clears the screen after the echo, so
/// the prompt is not always at the start of a line.
pub fn say_all(cpu: &mut Cpu, console: &Console, lines: &[&str]) {
    for line in lines {
        console.push_input(format!("{line}\r").as_bytes());
        run_until(cpu, console, 2_000_000_000, |output| output.ends_with("> "));
    }
}

/// A 64 MB FAT32 card image made with mkfs.vfat. The tests that use it are ignored and already
/// need the firmware, and they need this tool as well (dosfstools): without it a test fails and
/// says so, and does not pass having tested nothing. The file lives in the temp directory under
/// the test's own name.
pub fn fat32_image(name: &str) -> Vec<u8> {
    let path = std::env::temp_dir().join(format!("cmm2-core-{}-{name}.img", std::process::id()));
    std::fs::File::create(&path)
        .and_then(|file| file.set_len(64 << 20))
        .unwrap();
    // without --invariant the time of day is in the volume's serial number and its label's date,
    // and the firmware then runs a few cycles differently from one image to the next: enough to
    // change what the data cache holds later, and with it what a program's timing measures
    let made = std::process::Command::new("mkfs.vfat")
        .args(["-F", "32", "-n", "CMM2", "--invariant"])
        .arg(&path)
        .output();
    let image = match made {
        Ok(output) if output.status.success() => Ok(std::fs::read(&path).unwrap()),
        Ok(output) => Err(format!(
            "mkfs.vfat: {}",
            String::from_utf8_lossy(&output.stderr)
        )),
        Err(err) => Err(format!(
            "this test needs mkfs.vfat (the dosfstools package) to make a card image: {err}"
        )),
    };
    std::fs::remove_file(&path).unwrap();
    image.unwrap_or_else(|message| panic!("{message}"))
}

/// A little-endian number of up to four bytes.
fn le(bytes: &[u8]) -> usize {
    bytes.iter().rev().fold(0, |n, &b| n << 8 | b as usize)
}

/// Where things are in a FAT32 image, in bytes.
struct Fat32 {
    fat: usize,
    fat_size: usize,
    fats: usize,
    data: usize,
    cluster_size: usize,
    root: usize,
}

impl Fat32 {
    fn of(image: &[u8]) -> Fat32 {
        let sector = le(&image[11..13]);
        let fat = le(&image[14..16]) * sector;
        let fats = image[16] as usize;
        let fat_size = le(&image[36..40]) * sector;
        Fat32 {
            fat,
            fat_size,
            fats,
            data: fat + fats * fat_size,
            cluster_size: image[13] as usize * sector,
            root: le(&image[44..48]),
        }
    }

    fn cluster(&self, n: usize) -> std::ops::Range<usize> {
        let start = self.data + (n - 2) * self.cluster_size;
        start..start + self.cluster_size
    }

    fn next(&self, image: &[u8], n: usize) -> usize {
        le(&image[self.fat + 4 * n..][..4]) & 0x0FFF_FFFF
    }

    /// The bytes of the chain of clusters that starts at `n`.
    fn chain(&self, image: &[u8], mut n: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        while (2..0x0FFF_FFF8).contains(&n) {
            bytes.extend_from_slice(&image[self.cluster(n)]);
            n = self.next(image, n);
        }
        bytes
    }
}

/// The contents of the file `name` (8.3 as stored: eight characters of name and three of
/// extension, blank padded) in the root directory of a FAT32 image.
pub fn fat32_file(image: &[u8], name: &[u8; 11]) -> Option<Vec<u8>> {
    let disk = Fat32::of(image);
    let root = disk.chain(image, disk.root);
    let entry = root.chunks(32).find(|entry| entry[..11] == name[..])?;
    let mut file = disk.chain(image, le(&entry[20..22]) << 16 | le(&entry[26..28]));
    file.truncate(le(&entry[28..32]));
    Some(file)
}

/// Puts a file in the root directory of a FAT32 image. The directory has to have room for it in
/// its first cluster, and the free clusters are looked for from the first.
pub fn fat32_add(image: &mut [u8], name: &[u8; 11], bytes: &[u8]) {
    let disk = Fat32::of(image);
    let free: Vec<usize> = (2..disk.fat_size / 4)
        .filter(|&n| disk.next(image, n) == 0)
        .take(bytes.len().div_ceil(disk.cluster_size))
        .collect();
    for (i, part) in bytes.chunks(disk.cluster_size).enumerate() {
        let next = free.get(i + 1).map_or(0x0FFF_FFFF, |&n| n as u32);
        for fat in 0..disk.fats {
            let at = disk.fat + fat * disk.fat_size + 4 * free[i];
            image[at..at + 4].copy_from_slice(&next.to_le_bytes());
        }
        image[disk.cluster(free[i])][..part.len()].copy_from_slice(part);
    }
    let entry = image[disk.cluster(disk.root)]
        .chunks_mut(32)
        .find(|entry| entry[0] == 0)
        .expect("room in the directory");
    let first = (free[0] as u32).to_le_bytes();
    entry[..11].copy_from_slice(name);
    entry[11] = 0x20;
    entry[20..22].copy_from_slice(&first[2..]);
    entry[26..28].copy_from_slice(&first[..2]);
    entry[28..32].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
}
