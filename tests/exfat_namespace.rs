mod support;

use sdmmc_async::testing::RamCard;
use sdmmc_async::{Error, Volume};
use support::{block_on, exfat_image_writable, read_all};

type Vol = Volume<RamCard>;

fn fresh() -> Vol {
    block_on(Volume::mount(RamCard::new(exfat_image_writable(&[])))).unwrap()
}

fn remount(mut volume: Vol) -> Vol {
    block_on(volume.sync()).unwrap();
    block_on(Volume::mount(RamCard::new(
        volume.into_device().into_image(),
    )))
    .unwrap()
}

fn names(volume: &mut Vol, path: &str) -> Vec<String> {
    let mut dir = block_on(volume.open_dir(path)).unwrap();
    let mut out = Vec::new();
    while let Some(entry) = block_on(volume.next_entry(&mut dir)).unwrap() {
        out.push(entry.name.as_str().to_string());
    }
    out.sort();
    out
}

fn put(volume: &mut Vol, path: &str, data: &[u8]) {
    let mut file = block_on(volume.create_file(path)).unwrap();
    assert_eq!(
        block_on(volume.write_file(&mut file, data)).unwrap(),
        data.len()
    );
    block_on(volume.flush_file(&mut file)).unwrap();
}

fn get(volume: &mut Vol, path: &str) -> Vec<u8> {
    let mut file = block_on(volume.open_file(path)).unwrap();
    read_all(volume, &mut file)
}

fn pattern(length: usize, seed: u8) -> Vec<u8> {
    (0..length)
        .map(|index| (index as u8).wrapping_mul(29).wrapping_add(seed))
        .collect()
}

#[test]
fn a_created_file_is_there_after_a_remount() {
    let mut volume = fresh();
    put(&mut volume, "HELLO.TXT", b"hi");
    let mut volume = remount(volume);
    assert_eq!(names(&mut volume, ""), ["HELLO.TXT"]);
    assert_eq!(get(&mut volume, "hello.txt"), b"hi");
}

#[test]
fn long_and_mixed_case_names_round_trip() {
    let mut volume = fresh();
    let all = [
        "Mixed.Case",
        "a-very-long-file-name.gcode",
        "with space.txt",
        "ünïcode-näme.txt",
        "many.dots.in.name.txt",
        ".hidden",
        "UPPER.TXT",
    ];
    for (index, name) in all.iter().enumerate() {
        put(&mut volume, name, &pattern(40 + index, index as u8));
    }
    let mut volume = remount(volume);
    let mut expected: Vec<String> = all.iter().map(|name| name.to_string()).collect();
    expected.sort();
    assert_eq!(names(&mut volume, ""), expected);
    for (index, name) in all.iter().enumerate() {
        assert_eq!(
            get(&mut volume, name),
            pattern(40 + index, index as u8),
            "{name}"
        );
    }
}

#[test]
fn invalid_names_are_refused() {
    let mut volume = fresh();
    for bad in [
        "",
        "a:b",
        "a*b",
        "a?b",
        "a\"b",
        "a<b",
        "a|b",
        "a\\b",
        "trailing.",
        "trailing ",
        "ctl\u{1}x",
    ] {
        assert!(
            matches!(block_on(volume.create_file(bad)), Err(Error::InvalidName)),
            "{bad:?}"
        );
    }
    let long = "x".repeat(256);
    assert!(matches!(
        block_on(volume.create_file(&long)),
        Err(Error::NameTooLong)
    ));
    let longest = "y".repeat(255);
    put(&mut volume, &longest, b"ok");
    let mut volume = remount(volume);
    assert_eq!(get(&mut volume, &longest), b"ok");
}

#[test]
fn directories_nest_and_hold_files() {
    let mut volume = fresh();
    block_on(volume.create_dir("GCODE")).unwrap();
    block_on(volume.create_dir("GCODE/old stuff")).unwrap();
    put(&mut volume, "GCODE/benchy.gco", &pattern(1500, 3));
    put(&mut volume, "GCODE/old stuff/a.gco", b"old");
    let mut volume = remount(volume);
    assert_eq!(names(&mut volume, ""), ["GCODE"]);
    assert_eq!(names(&mut volume, "GCODE"), ["benchy.gco", "old stuff"]);
    assert_eq!(names(&mut volume, "GCODE/old stuff"), ["a.gco"]);
    assert_eq!(get(&mut volume, "gcode/BENCHY.GCO"), pattern(1500, 3));
    assert!(matches!(
        block_on(volume.create_file("MISSING/x.txt")),
        Err(Error::NotFound)
    ));
    assert!(matches!(
        block_on(volume.create_file("GCODE/benchy.gco/x")),
        Err(Error::NotADirectory)
    ));
}

#[test]
fn a_directory_that_fills_up_grows() {
    let mut volume = fresh();
    block_on(volume.create_dir("D")).unwrap();
    // One cluster (one sector here) holds 16 entries; long names need more than one each.
    for index in 0..60 {
        put(
            &mut volume,
            &format!("D/file-number-{index:03}.txt"),
            &[index as u8],
        );
    }
    let mut volume = remount(volume);
    assert_eq!(names(&mut volume, "D").len(), 60);
    for index in 0..60 {
        assert_eq!(
            get(&mut volume, &format!("D/file-number-{index:03}.txt")),
            [index as u8]
        );
    }
}

#[test]
fn removing_a_file_frees_its_space_and_its_name() {
    let mut volume = fresh();
    put(&mut volume, "BIG.BIN", &pattern(100 * 512, 1));
    block_on(volume.remove_file("big.bin")).unwrap();
    assert!(matches!(
        block_on(volume.open_file("BIG.BIN")),
        Err(Error::NotFound)
    ));
    // The space is free again: a file as big can be written twice over.
    put(&mut volume, "A.BIN", &pattern(150 * 512, 2));
    block_on(volume.remove_file("A.BIN")).unwrap();
    put(&mut volume, "B.BIN", &pattern(150 * 512, 3));
    put(&mut volume, "BIG.BIN", b"again");
    let mut volume = remount(volume);
    assert_eq!(names(&mut volume, ""), ["B.BIN", "BIG.BIN"]);
    assert_eq!(get(&mut volume, "B.BIN"), pattern(150 * 512, 3));
}

#[test]
fn removing_a_file_with_a_long_name_removes_all_its_entries() {
    let mut volume = fresh();
    put(&mut volume, "a-very-long-file-name.gcode", b"x");
    put(&mut volume, "keep.txt", b"k");
    block_on(volume.remove_file("a-very-long-file-name.gcode")).unwrap();
    let mut volume = remount(volume);
    assert_eq!(names(&mut volume, ""), ["keep.txt"]);
    // The slots are reusable.
    put(&mut volume, "another-long-file-name.gcode", b"y");
    let mut volume = remount(volume);
    assert_eq!(
        names(&mut volume, ""),
        ["another-long-file-name.gcode", "keep.txt"]
    );
}

#[test]
fn only_empty_directories_can_be_removed() {
    let mut volume = fresh();
    block_on(volume.create_dir("D")).unwrap();
    put(&mut volume, "D/f.txt", b"x");
    assert!(matches!(
        block_on(volume.remove_dir("D")),
        Err(Error::NotEmpty)
    ));
    assert!(matches!(
        block_on(volume.remove_file("D")),
        Err(Error::NotAFile)
    ));
    block_on(volume.remove_file("D/f.txt")).unwrap();
    block_on(volume.remove_dir("D")).unwrap();
    assert!(matches!(
        block_on(volume.remove_dir("D")),
        Err(Error::NotFound)
    ));
    let mut volume = remount(volume);
    assert!(names(&mut volume, "").is_empty());
}

#[test]
fn renaming_in_the_same_directory_keeps_the_data() {
    let mut volume = fresh();
    put(&mut volume, "old.txt", b"data");
    block_on(volume.rename("old.txt", "a-longer-new-name.txt")).unwrap();
    let mut volume = remount(volume);
    assert_eq!(names(&mut volume, ""), ["a-longer-new-name.txt"]);
    assert_eq!(get(&mut volume, "a-longer-new-name.txt"), b"data");
}

#[test]
fn renaming_can_only_change_the_case() {
    let mut volume = fresh();
    put(&mut volume, "name.txt", b"data");
    block_on(volume.rename("name.txt", "Name.TXT")).unwrap();
    let mut volume = remount(volume);
    assert_eq!(names(&mut volume, ""), ["Name.TXT"]);
}

#[test]
fn renaming_onto_an_existing_name_is_refused() {
    let mut volume = fresh();
    put(&mut volume, "a.txt", b"a");
    put(&mut volume, "b.txt", b"b");
    assert!(matches!(
        block_on(volume.rename("a.txt", "B.TXT")),
        Err(Error::AlreadyExists)
    ));
    assert_eq!(get(&mut volume, "a.txt"), b"a");
    assert_eq!(get(&mut volume, "b.txt"), b"b");
}

#[test]
fn moving_a_file_between_directories_works() {
    let mut volume = fresh();
    block_on(volume.create_dir("ONE")).unwrap();
    block_on(volume.create_dir("TWO")).unwrap();
    put(&mut volume, "ONE/f.bin", &pattern(900, 4));
    block_on(volume.rename("ONE/f.bin", "TWO/moved.bin")).unwrap();
    let mut volume = remount(volume);
    assert!(names(&mut volume, "ONE").is_empty());
    assert_eq!(get(&mut volume, "TWO/moved.bin"), pattern(900, 4));
}

#[test]
fn moving_a_directory_fixes_its_parent_link_and_refuses_to_move_into_itself() {
    let mut volume = fresh();
    block_on(volume.create_dir("A")).unwrap();
    block_on(volume.create_dir("A/B")).unwrap();
    block_on(volume.create_dir("C")).unwrap();
    put(&mut volume, "A/B/f.txt", b"deep");
    assert!(matches!(
        block_on(volume.rename("A", "A/B/A")),
        Err(Error::InvalidOperation)
    ));
    block_on(volume.rename("A/B", "C/B")).unwrap();
    let mut volume = remount(volume);
    assert!(names(&mut volume, "A").is_empty());
    assert_eq!(get(&mut volume, "C/B/f.txt"), b"deep");
    // `..` of the moved directory points at its new parent: the directory's second entry.
    let mut dir = block_on(volume.open_dir("C/B")).unwrap();
    assert_eq!(
        block_on(volume.next_entry(&mut dir))
            .unwrap()
            .unwrap()
            .name
            .as_str(),
        "f.txt"
    );
}

#[test]
fn a_file_created_then_written_to_later_through_open_file_keeps_its_name() {
    let mut volume = fresh();
    block_on(volume.create_file("later.txt")).unwrap();
    let mut volume = remount(volume);
    let mut file = block_on(volume.open_file("later.txt")).unwrap();
    block_on(volume.write_file(&mut file, b"now")).unwrap();
    block_on(volume.flush_file(&mut file)).unwrap();
    let mut volume = remount(volume);
    assert_eq!(get(&mut volume, "later.txt"), b"now");
}

#[test]
fn names_are_taken_regardless_of_case() {
    let mut volume = fresh();
    put(&mut volume, "Report-2024.txt", b"a");
    assert!(matches!(
        block_on(volume.create_file("report-2024.TXT")),
        Err(Error::AlreadyExists)
    ));
    // A file stored in lower case is found in any case and keeps its own.
    let mut volume = remount(volume);
    assert_eq!(names(&mut volume, ""), ["Report-2024.txt"]);
    assert_eq!(get(&mut volume, "REPORT-2024.TXT"), b"a");
}

/// Turns the stream flags of directory `name` in the root into "no FAT chain" (what some formatters and Windows do for
/// directories), fixing the set checksum.
fn make_contiguous(image: &mut [u8], name: char) {
    let root = 32 * 512; // the synthetic image's cluster heap starts at sector 32 and the root is its first cluster
    for offset in (0..512).step_by(32) {
        let at = root + offset;
        if image[at] == 0x85
            && image[at + 32] == 0xc0
            && image[at + 64] == 0xc1
            && image[at + 66] == name as u8
        {
            image[at + 33] |= 0x02;
            let count = 1 + image[at + 1] as usize;
            let mut checksum = 0u16;
            for index in 0..count * 32 {
                if index == 2 || index == 3 {
                    continue;
                }
                checksum = checksum
                    .rotate_right(1)
                    .wrapping_add(u16::from(image[at + index]));
            }
            image[at + 2..at + 4].copy_from_slice(&checksum.to_le_bytes());
            return;
        }
    }
    panic!("no entry for {name}");
}

#[test]
fn a_contiguous_directory_grows_in_place_and_then_becomes_a_chain() {
    let mut volume = fresh();
    block_on(volume.create_dir("D")).unwrap();
    // The cluster after D's is taken, so D cannot grow in place for long.
    block_on(volume.create_dir("E")).unwrap();
    put(&mut volume, "E/blocker.bin", &pattern(3000, 1));
    let mut image = {
        block_on(volume.sync()).unwrap();
        volume.into_device().into_image()
    };
    make_contiguous(&mut image, 'D');
    let mut volume = block_on(Volume::mount(RamCard::new(image))).unwrap();
    for index in 0..40 {
        put(
            &mut volume,
            &format!("D/file-number-{index:03}.txt"),
            &[index as u8],
        );
    }
    let mut volume = remount(volume);
    assert_eq!(names(&mut volume, "D").len(), 40);
    for index in 0..40 {
        assert_eq!(
            get(&mut volume, &format!("D/file-number-{index:03}.txt")),
            [index as u8]
        );
    }
    assert_eq!(get(&mut volume, "E/blocker.bin"), pattern(3000, 1));
}

#[test]
fn renaming_to_the_same_name_or_a_new_case_keeps_the_file_reachable() {
    for (from, to) in [
        ("NAME.TXT", "NAME.TXT"),
        ("NAME.TXT", "name.txt"),
        ("name.txt", "NAME.TXT"),
        ("Mixed-Case.Txt", "Mixed-Case.Txt"),
        ("Mixed-Case.Txt", "mixed-case.txt"),
    ] {
        let mut volume = fresh();
        put(&mut volume, from, b"data");
        block_on(volume.rename(from, to)).unwrap_or_else(|e| panic!("{from} -> {to}: {e:?}"));
        let mut volume = remount(volume);
        assert_eq!(names(&mut volume, ""), [to], "{from} -> {to}");
        assert_eq!(get(&mut volume, to), b"data", "{from} -> {to}");
    }
}

#[test]
fn names_are_limited_to_255_bytes_so_that_they_can_be_read_back() {
    let mut volume = fresh();
    // 100 characters of 3 bytes each: 300 bytes, 100 UTF-16 units.
    let too_long = "日".repeat(100);
    assert!(matches!(
        block_on(volume.create_file(&too_long)),
        Err(Error::NameTooLong)
    ));
    assert!(matches!(
        block_on(volume.create_dir(&too_long)),
        Err(Error::NameTooLong)
    ));
    put(&mut volume, "short.txt", b"x");
    assert!(matches!(
        block_on(volume.rename("short.txt", &too_long)),
        Err(Error::NameTooLong)
    ));
    // The longest that fits: 85 characters of 3 bytes is 255 bytes.
    let longest = "日".repeat(85);
    put(&mut volume, &longest, b"ok");
    let mut volume = remount(volume);
    assert_eq!(get(&mut volume, &longest), b"ok");
    assert_eq!(names(&mut volume, "").len(), 2);
}
