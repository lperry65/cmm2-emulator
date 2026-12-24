//! The real firmware with a card in the socket, and with none.

mod common;

use cmm2_core::{Console, Cpu, Irqs, cmm2_memory};
use common::*;

// The CMM2 has no SAVE or LOAD for programs: AUTOSAVE takes a program typed at the console
// into a file (F1, as ESC O P, ends it and loads the file too), and RUN and LIST take a file
// name. The first command that reaches the card also initialises it, which costs about 5
// million instructions (the bit-bang runs slowly until the card is up); the later ones are
// quick.
#[test]
#[ignore = "needs the real firmware: CMM2_FIRMWARE=<path> cargo test -- --ignored"]
fn real_firmware_lists_saves_and_runs_a_program_on_a_card() {
    let image = fat32_image("saves");
    let firmware = firmware();
    let irqs = Irqs::new();
    let memory = cmm2_memory(&irqs);
    let console = memory.console();
    let sd = memory.sd_slot();
    sd.insert(image).unwrap();
    let mut cpu = Cpu::new(&firmware, memory, irqs).unwrap();
    boot_to_second_prompt(&mut cpu, &console);
    let mut say = |keys: &str| type_keys(&mut cpu, &console, keys).0;

    let files = say("FILES\r");
    assert!(files.contains("0 directories, 0 files"), "{files:?}");
    assert!(!files.contains("not found"), "{files:?}");
    say("NEW\r");
    let saved = say("AUTOSAVE \"T.BAS\"\rPRINT \"FROM THE CARD\"\r\x1bOP");
    assert!(saved.contains("Saved to SDcard"), "{saved:?}");
    let files = say("FILES\r");
    assert!(files.contains("T.BAS"), "{files:?}");

    // The program in memory is the one just saved. After NEW it is gone, and comes back
    // from the card.
    assert!(say("LIST\r").contains("PRINT \"FROM THE CARD\""));
    say("NEW\r");
    assert!(!say("LIST\r").contains("FROM THE CARD"));
    assert!(say("LIST \"T.BAS\"\r").contains("PRINT \"FROM THE CARD\""));
    let ran = say("RUN \"T.BAS\"\r");
    assert!(ran.contains("FROM THE CARD\r\n"), "{ran:?}");

    let image = sd.eject().unwrap();
    let file = fat32_file(&image, b"T       BAS").expect("no T.BAS on the card");
    assert!(String::from_utf8_lossy(&file).contains("PRINT \"FROM THE CARD\""));
}

// Boots with a card in the socket, AUTOSAVEs a program into `file` (an 8.3 name such as
// "T.BAS"), loads it with F1, and RUNs it. `feed` is what types the program: it pushes the lines
// and lets the firmware run. Returns the output of RUN and the file as it was saved on the card.
fn autosave(name: &str, file: &str, feed: impl FnOnce(&mut Cpu, &Console)) -> (String, Vec<u8>) {
    let firmware = firmware();
    let irqs = Irqs::new();
    let memory = cmm2_memory(&irqs);
    let console = memory.console();
    let sd = memory.sd_slot();
    sd.insert(fat32_image(name)).unwrap();
    let mut cpu = Cpu::new(&firmware, memory, irqs).unwrap();
    boot_to_second_prompt(&mut cpu, &console);

    // The 10 million instructions after AUTOSAVE are needed: the first command to reach the card
    // initialises it, which takes about 5 million, and lines typed before it is up are lost (with
    // none or 2 million the paced test below fails).
    console.push_input(format!("AUTOSAVE \"{file}\"\r").as_bytes());
    cpu.run(10_000_000);
    feed(&mut cpu, &console);
    console.push_input(b"\x1bOP");
    run_until(&mut cpu, &console, 2_000_000_000, |output| {
        output.contains("Saved to SDcard\r\n> ")
    });
    let ran = type_keys(&mut cpu, &console, &format!("RUN \"{file}\"\r")).0;

    let (stem, extension) = file.split_once('.').unwrap();
    let fat_name = format!("{stem:<8}{extension:<3}");
    let image = sd.eject().unwrap();
    let saved = fat32_file(&image, fat_name.as_bytes().try_into().unwrap())
        .unwrap_or_else(|| panic!("no {file} on the card"));
    (ran, saved)
}

// Issue 64: MMBasic ranks identifiers, and from rank 63 up it builds the code with a divide by 63
// that the compiler turned into a SMULL by 0x82082083. The core ran SMULL unsigned, so a program
// with more than about 85 distinct names got corrupt tokens, and RUN stopped with "Program damaged:
// symbol table". Before the fix that was all RUN printed.
#[test]
#[ignore = "needs the real firmware: CMM2_FIRMWARE=<path> cargo test -- --ignored"]
fn real_firmware_runs_a_program_with_a_hundred_identifiers() {
    let mut lines: Vec<String> = (0..100).map(|n| format!("CONST C{n:03} = {n}")).collect();
    lines.extend(["PRINT \"SUM\"; C099", "END", "SUB SUBA", "END SUB"].map(String::from));

    // The console's input buffer is small, so I feed AUTOSAVE a line at a time and let the firmware
    // catch up before the next. Each line ends in LF, which the test sends itself. The firmware's
    // console reader makes an LF after a CR only once nothing has arrived for 3 ms, so a pasted
    // program stores bare CRs between the lines on the real board too, and the loader does not
    // take a bare CR as a line end (RUN says "Line is too long").
    let (ran, _) = autosave("identifiers", "IDS.BAS", |cpu, console| {
        for line in &lines {
            console.push_input(format!("{line}\n").as_bytes());
            cpu.run(300_000);
            console.take_output();
        }
    });
    assert!(!ran.contains("damaged"), "{ran:?}");
    assert!(ran.contains("SUM 99"), "{ran:?}");
}

// The three lines of the two CR tests, each ending in CR as the Enter key sends it.
const THREE_LINES: [&str; 3] = ["A=1\r", "B=2\r", "PRINT \"SUM\";A+B\r"];

// The firmware's console reader returns an LF of its own after a CR only once nothing has arrived
// for 3 ms, which a person typing leaves after every Enter and a pasted program does not. In this
// emulator a pause of 500,000 instructions per line still stores bare CRs after lines 1 and 2, and
// 650,000 stores CRLF throughout; with 2 million after every line the file gets CRLF as for a
// person typing.
#[test]
#[ignore = "needs the real firmware: CMM2_FIRMWARE=<path> cargo test -- --ignored"]
fn real_firmware_autosave_stores_crlf_for_lines_typed_with_a_pause() {
    let (ran, file) = autosave("crtest_paced", "CRTEST.BAS", |cpu, console| {
        for line in THREE_LINES {
            console.push_input(line.as_bytes());
            cpu.run(2_000_000);
        }
    });
    assert_eq!(file, b"A=1\r\nB=2\r\nPRINT \"SUM\";A+B\r\n", "{file:?}");
    assert!(ran.contains("SUM 3"), "{ran:?}");
}

// Pushed in one chunk the lines arrive with no gap, so the firmware stores bare CRs between them
// (the last CR gets its LF, as the 2 million instructions after it are quiet), and the loader then
// takes the file as one long line and does not run it. The LF comes from 3 ms of silence and not
// from any USART register.
#[test]
#[ignore = "needs the real firmware: CMM2_FIRMWARE=<path> cargo test -- --ignored"]
fn real_firmware_autosave_stores_bare_cr_for_lines_pasted_without_a_pause() {
    let (ran, file) = autosave("crtest_pasted", "CRTEST.BAS", |cpu, console| {
        console.push_input(THREE_LINES.concat().as_bytes());
        cpu.run(2_000_000);
    });
    assert!(file.starts_with(b"A=1\rB=2\r"), "{file:?}");
    assert!(!ran.contains("SUM 3"), "{ran:?}");
    // The failure to look for is the loader's, not a missing file.
    assert!(
        ran.contains("Error in line 1: Expression syntax"),
        "{ran:?}"
    );
}

// A card with its write-protect switch on is read, and the firmware refuses a write to it, with
// its own message; the image is left as it was and the card is not marked as written to.
#[test]
#[ignore = "needs the real firmware: CMM2_FIRMWARE=<path> cargo test -- --ignored"]
fn real_firmware_refuses_to_write_to_a_write_protected_card() {
    let image = fat32_image("protected");
    let firmware = firmware();
    let irqs = Irqs::new();
    let memory = cmm2_memory(&irqs);
    let console = memory.console();
    let sd = memory.sd_slot();
    sd.insert(image.clone()).unwrap();
    sd.set_write_protected(true);
    let mut cpu = Cpu::new(&firmware, memory, irqs).unwrap();
    boot_to_second_prompt(&mut cpu, &console);
    let mut say = |keys: &str| type_keys(&mut cpu, &console, keys).0;

    let files = say("FILES\r");
    assert!(files.contains("0 directories, 0 files"), "{files:?}");
    let refused = say("OPEN \"W.TXT\" FOR OUTPUT AS #1\r");
    assert!(refused.contains("write protected"), "{refused:?}");
    assert!(!sd.modified());
    assert_eq!(sd.eject().unwrap(), image);
}

// With no card the socket reports it empty, and the firmware says so without a card to ask.
#[test]
#[ignore = "needs the real firmware: CMM2_FIRMWARE=<path> cargo test -- --ignored"]
fn real_firmware_says_the_card_is_not_present_with_no_card() {
    let firmware = firmware();
    let irqs = Irqs::new();
    let memory = cmm2_memory(&irqs);
    let console = memory.console();
    let mut cpu = Cpu::new(&firmware, memory, irqs).unwrap();
    boot_to_second_prompt(&mut cpu, &console);

    // The first error the firmware prints after a boot comes out empty (not understood yet),
    // so the second FILES is the one that says it.
    type_keys(&mut cpu, &console, "FILES\r");
    let (files, _) = type_keys(&mut cpu, &console, "FILES\r");
    assert!(files.contains("SD card not present"), "{files:?}");
}

#[test]
#[ignore = "needs mkfs.vfat (the dosfstools package)"]
fn a_card_image_is_the_same_whenever_it_is_made() {
    let first = fat32_image("first");
    // past the second in which the first was made
    std::thread::sleep(std::time::Duration::from_millis(1100));
    assert!(
        fat32_image("second") == first,
        "the time of day is in the image"
    );
}
