//! The slot: what a cache keeps in place of an address, and the checkout that turns it back.

use super::*;

/// `mov eax,[rdi]; add eax,1; mov [rdi],eax; ret`: adds one to the u32 at the context pointer.
const ADD_ONE: [u8; 8] = [0x8b, 0x07, 0x83, 0xc0, 0x01, 0x89, 0x07, 0xc3];
/// The same with 2.
const ADD_TWO: [u8; 8] = [0x8b, 0x07, 0x83, 0xc0, 0x02, 0x89, 0x07, 0xc3];

fn seal(pool: &mut CodePool, bytes: &[u8]) -> Slot {
    let mut emitter = pool.begin(bytes.len()).unwrap();
    emitter.writer().emit(bytes).unwrap();
    emitter.seal().unwrap().slot()
}

fn run(code: &CodeRef<'_>) -> u32 {
    let mut value = 10u32;
    code.invoke(&mut value);
    value
}

#[test]
fn a_slot_checks_out_the_region_it_was_made_from() {
    let _guard = test_lock();
    let mut pool = CodePool::new(64 * 1024).unwrap();
    let first = seal(&mut pool, &ADD_ONE);
    let second = seal(&mut pool, &ADD_TWO);
    assert_ne!(first, second);
    assert_eq!(run(&pool.checkout(first).expect("first")), 11);
    assert_eq!(run(&pool.checkout(second).expect("second")), 12);
    // Again: a slot is a value, and checking out leaves it good.
    assert_eq!(run(&pool.checkout(first).expect("first again")), 11);
}

#[test]
fn a_slot_keeps_no_address() {
    let _guard = test_lock();
    let mut pool = CodePool::new(64 * 1024).unwrap();
    let mut emitter = pool.begin(ADD_ONE.len()).unwrap();
    emitter.writer().emit(&ADD_ONE).unwrap();
    let code = emitter.seal().unwrap();
    let address = code.addr();
    let slot = code.slot();
    assert!(
        !format!("{slot:?}").contains(&format!("{address}")),
        "{slot:?} holds the address {address:#x}"
    );
    assert!(
        !format!("{slot:?}").contains(&format!("{address:x}")),
        "{slot:?} holds the address {address:#x}"
    );
}

#[test]
fn a_slot_is_two_plain_numbers() {
    // An offset and a mapping generation: room for nothing that could be an address and a
    // length, or a pointer.
    assert_eq!(
        std::mem::size_of::<Slot>(),
        std::mem::size_of::<usize>() + std::mem::size_of::<u64>()
    );
}

#[test]
fn a_slot_does_not_survive_the_rotation_of_the_pool_that_made_it() {
    let _guard = test_lock();
    let mut pool = CodePool::new(2 * 4096).unwrap();
    let before = pool.generation();
    let old = seal(&mut pool, &ADD_ONE);
    seal(&mut pool, &ADD_TWO);
    assert_eq!(pool.rotations(), 0);
    // The third region does not fit: the pool rotates to a fresh mapping, whose first page is
    // the page the old slot names.
    let fresh = seal(&mut pool, &ADD_TWO);
    assert_eq!(pool.rotations(), 1);
    assert_ne!(pool.generation(), before, "a new mapping, a new generation");
    assert!(pool.checkout(old).is_none(), "the old slot is stale");
    assert_eq!(run(&pool.checkout(fresh).expect("fresh")), 12);
}

#[test]
fn a_slot_does_not_check_out_of_another_pool() {
    let _guard = test_lock();
    let mut one = CodePool::new(64 * 1024).unwrap();
    let mut other = CodePool::new(64 * 1024).unwrap();
    let slot = seal(&mut one, &ADD_ONE);
    seal(&mut other, &ADD_TWO);
    assert_ne!(one.generation(), other.generation());
    assert!(other.checkout(slot).is_none());
}

#[test]
fn a_slot_of_a_pool_that_lost_its_mapping_is_refused() {
    let _guard = test_lock();
    let mut pool = CodePool::new(4096).unwrap();
    let slot = seal(&mut pool, &ADD_ONE);
    // The remap after a full pool fails: the pool holds no mapping, and so no slot is good.
    pool.force_next_mmap_failure();
    assert!(matches!(pool.begin(8), Err(PoolError::MapFailed)));
    assert!(pool.checkout(slot).is_none());
}
