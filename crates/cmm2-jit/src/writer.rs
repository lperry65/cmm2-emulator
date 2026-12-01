//! The byte cursor: assemble instruction bytes into a caller-owned buffer, with label
//! references that close at the end.
//!
//! A [`Label`] names a position in the buffer. `bind` fixes it, a branch may reference it
//! before or after that, and a branch writes a one- or four-byte placeholder plus a fixup.
//! `finish` patches every fixup with the displacement measured from the end of the branch
//! instruction — the x86 rule, checked byte-for-byte against GNU `as` — and then seals
//! the writer.
//! Writing after `finish` is `WriterError::Sealed`, not a silent overwrite of bytes the
//! caller may already have made executable.
//!
//! Every failure is a value, never a silent byte and never a panic: a label used but never
//! bound (`Unresolved`), a target that does not fit its field (`OutOfRange` — the
//! displacement is checked before it is stored, so a wrapped byte never lands in the
//! buffer), and a buffer that runs out (`NoRoom`, before any of the bytes go in). A
//! `finish` that fails may leave the buffer partially patched (fixups before the failing
//! one are applied) and the writer unsealed, so the caller discards the region instead of
//! executing it.

/// A position inside a [`Writer`]'s buffer, referenced before or after it is bound.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct Label(usize);

/// The width of a branch's displacement field. x86-64 near branches take either form.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum BranchSize {
    Rel8,
    Rel32,
}

impl BranchSize {
    fn bytes(self) -> usize {
        match self {
            BranchSize::Rel8 => 1,
            BranchSize::Rel32 => 4,
        }
    }
}

/// Everything the writer refuses to do quietly.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum WriterError {
    /// `emit` or a branch placeholder needed `needed` bytes with `left` before the end.
    NoRoom { needed: usize, left: usize },
    /// The label number was never handed out by this writer.
    UnknownLabel(usize),
    /// `bind` was called twice for one label.
    AlreadyBound(usize),
    /// A fixup referenced a label that no `bind` ever fixed; caught at `finish`.
    Unresolved(usize),
    /// A resolved displacement does not fit its field. The placeholder byte(s) stay
    /// unpoked; the region must be discarded. The `Rel8` arm is tested; the `Rel32` arm is
    /// defensive — no pool under 2 GiB can reach it.
    OutOfRange {
        label: usize,
        displacement: isize,
        width: BranchSize,
    },
    /// A request to write or bind after `finish`.
    Sealed,
}

/// One branch displacement waiting for its label.
#[derive(Copy, Clone, Debug)]
struct Fixup {
    /// Where the displacement field starts.
    patch_at: usize,
    /// The address right after the branch instruction: x86 displacements count from here.
    next_instruction: usize,
    label: usize,
    width: BranchSize,
}

/// A cursor over `buf` that assembles bytes and closes label references at `finish`.
pub(crate) struct Writer<'buf> {
    buf: &'buf mut [u8],
    pos: usize,
    labels: Vec<Option<usize>>,
    fixups: Vec<Fixup>,
    sealed: bool,
}

impl<'buf> Writer<'buf> {
    pub(crate) fn new(buf: &'buf mut [u8]) -> Writer<'buf> {
        Writer {
            buf,
            pos: 0,
            labels: Vec::new(),
            fixups: Vec::new(),
            sealed: false,
        }
    }

    /// The cursor position: the offset of the next byte to be written.
    pub(crate) fn offset(&self) -> usize {
        self.pos
    }

    /// A fresh label for this writer.
    pub(crate) fn new_label(&mut self) -> Label {
        let index = self.labels.len();
        self.labels.push(None);
        Label(index)
    }

    /// Fix `label` to the cursor's current position.
    pub(crate) fn bind(&mut self, label: Label) -> Result<(), WriterError> {
        self.check_open()?;
        let slot = self
            .labels
            .get_mut(label.0)
            .ok_or(WriterError::UnknownLabel(label.0))?;
        if slot.is_some() {
            return Err(WriterError::AlreadyBound(label.0));
        }
        *slot = Some(self.pos);
        Ok(())
    }

    /// Append already-encoded instruction bytes.
    pub(crate) fn emit(&mut self, bytes: &[u8]) -> Result<(), WriterError> {
        self.check_open()?;
        let end = self
            .pos
            .checked_add(bytes.len())
            .filter(|end| *end <= self.buf.len())
            .ok_or(WriterError::NoRoom {
                needed: bytes.len(),
                left: self.buf.len() - self.pos,
            })?;
        self.buf[self.pos..end].copy_from_slice(bytes);
        self.pos = end;
        Ok(())
    }

    /// Append a one-byte branch displacement placeholder, resolved at `finish`.
    pub(crate) fn rel8(&mut self, label: Label) -> Result<(), WriterError> {
        self.placeholder(label, BranchSize::Rel8)
    }

    /// Append a four-byte branch displacement placeholder, resolved at `finish`.
    pub(crate) fn rel32(&mut self, label: Label) -> Result<(), WriterError> {
        self.placeholder(label, BranchSize::Rel32)
    }

    fn placeholder(&mut self, label: Label, width: BranchSize) -> Result<(), WriterError> {
        self.check_open()?;
        if label.0 >= self.labels.len() {
            return Err(WriterError::UnknownLabel(label.0));
        }
        let field_bytes = width.bytes();
        let end = self
            .pos
            .checked_add(field_bytes)
            .filter(|end| *end <= self.buf.len())
            .ok_or(WriterError::NoRoom {
                needed: field_bytes,
                left: self.buf.len() - self.pos,
            })?;
        self.fixups.push(Fixup {
            patch_at: self.pos,
            next_instruction: end,
            label: label.0,
            width,
        });
        for byte in &mut self.buf[self.pos..end] {
            *byte = 0;
        }
        self.pos = end;
        Ok(())
    }

    /// Patch every fixup, seal the writer, and return the assembled bytes. Calling `finish`
    /// again after success returns the same bytes.
    pub(crate) fn finish(&mut self) -> Result<&[u8], WriterError> {
        if self.sealed {
            return Ok(&self.buf[..self.pos]);
        }
        for fixup in &self.fixups {
            let target = self
                .labels
                .get(fixup.label)
                .copied()
                .flatten()
                .ok_or(WriterError::Unresolved(fixup.label))?;
            let displacement = target as isize - fixup.next_instruction as isize;
            match fixup.width {
                BranchSize::Rel8 => {
                    let signed =
                        i8::try_from(displacement).map_err(|_| WriterError::OutOfRange {
                            label: fixup.label,
                            displacement,
                            width: BranchSize::Rel8,
                        })?;
                    self.buf[fixup.patch_at] = signed as u8;
                }
                BranchSize::Rel32 => {
                    let signed =
                        i32::try_from(displacement).map_err(|_| WriterError::OutOfRange {
                            label: fixup.label,
                            displacement,
                            width: BranchSize::Rel32,
                        })?;
                    self.buf[fixup.patch_at..fixup.next_instruction]
                        .copy_from_slice(&signed.to_le_bytes());
                }
            }
        }
        self.sealed = true;
        Ok(&self.buf[..self.pos])
    }

    /// The refusal every write path makes once the bytes have been closed.
    fn check_open(&self) -> Result<(), WriterError> {
        if self.sealed {
            Err(WriterError::Sealed)
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_and_offset_track_the_write_position() {
        let mut buf = [0u8; 16];
        let mut w = Writer::new(&mut buf);
        assert_eq!(w.offset(), 0);
        w.emit(&[0x48, 0x8b, 0x07]).unwrap();
        assert_eq!(w.offset(), 3);
        w.emit(&[0xc3]).unwrap();
        assert_eq!(w.finish().unwrap(), &[0x48, 0x8b, 0x07, 0xc3]);
    }

    #[test]
    fn a_forward_reference_closes_to_the_displacement_from_the_branch_end() {
        // The layout of `jz taken` over three filler bytes: the displacement is measured
        // from the end of the two-byte branch, the same rule `as` produced for `je`.
        let mut buf = [0u8; 16];
        let mut w = Writer::new(&mut buf);
        let taken = w.new_label();
        w.emit(&[0x74]).unwrap(); // jz
        w.rel8(taken).unwrap();
        w.emit(&[0x90, 0x90, 0x90]).unwrap();
        w.bind(taken).unwrap();
        assert_eq!(w.finish().unwrap(), &[0x74, 0x03, 0x90, 0x90, 0x90]);
    }

    #[test]
    fn a_backward_branch_resolves_to_a_negative_displacement() {
        // bind first, branch back: the two-byte `jmp` spans offsets 2..4, so its target
        // at 0 is displacement -4, measured from the end at 4.
        let mut buf = [0u8; 16];
        let mut w = Writer::new(&mut buf);
        let top = w.new_label();
        w.bind(top).unwrap();
        w.emit(&[0x90, 0x90]).unwrap();
        w.emit(&[0xeb]).unwrap(); // jmp
        w.rel8(top).unwrap();
        assert_eq!(w.finish().unwrap(), &[0x90, 0x90, 0xeb, 0xfc]);
    }

    #[test]
    fn a_rel32_closes_to_four_little_endian_displacement_bytes() {
        // call at 0: opcode byte plus four placeholder bytes, callee bound at offset 5:
        // displacement = 5 - (0 + 5) = 0, then the callee bytes.
        let mut buf = [0u8; 16];
        let mut w = Writer::new(&mut buf);
        let callee = w.new_label();
        w.emit(&[0xe8]).unwrap(); // call
        w.rel32(callee).unwrap();
        w.bind(callee).unwrap();
        w.emit(&[0xc3]).unwrap();
        assert_eq!(w.finish().unwrap(), &[0xe8, 0x00, 0x00, 0x00, 0x00, 0xc3]);

        // And a forward call: five instruction bytes, 295 filler bytes, target at 300, so
        // the displacement is 300 - 5 = 295.
        let mut far = vec![0u8; 512];
        let mut w = Writer::new(&mut far);
        let deep = w.new_label();
        w.emit(&[0xe8]).unwrap();
        w.rel32(deep).unwrap();
        for _ in 0..295 {
            w.emit(&[0x90]).unwrap();
        }
        w.bind(deep).unwrap();
        let code = w.finish().unwrap();
        assert_eq!(&code[1..5], &295i32.to_le_bytes());
    }

    #[test]
    fn a_backward_call_resolves_to_the_four_little_endian_bytes_of_a_negative_displacement() {
        // bind at 0, 50 filler bytes, then `call` back: the five-byte call spans 50..55,
        // so the target at 0 is displacement -55.
        let mut buf = vec![0u8; 512];
        let mut w = Writer::new(&mut buf);
        let top = w.new_label();
        w.bind(top).unwrap();
        for _ in 0..50 {
            w.emit(&[0x90]).unwrap();
        }
        w.emit(&[0xe8]).unwrap(); // call
        w.rel32(top).unwrap();
        let code = w.finish().unwrap();
        assert_eq!(&code[51..55], &(-55i32).to_le_bytes());
    }

    #[test]
    fn a_rel8_target_too_far_away_is_an_error_not_a_wrapped_byte() {
        let mut buf = vec![0u8; 512];
        let mut w = Writer::new(&mut buf);
        let far = w.new_label();
        w.emit(&[0x74]).unwrap(); // jz
        w.rel8(far).unwrap();
        for _ in 0..200 {
            w.emit(&[0x90]).unwrap();
        }
        w.bind(far).unwrap();
        let err = w.finish().unwrap_err();
        assert!(
            matches!(
                err,
                WriterError::OutOfRange {
                    displacement: 200,
                    width: BranchSize::Rel8,
                    ..
                }
            ),
            "expected an OutOfRange naming the displacement, got {err:?}"
        );
        // The placeholder was not poked to 0xC8, the low byte of the 200 that does not fit.
        assert_eq!(buf[1], 0x00);
    }

    #[test]
    fn a_label_used_but_never_bound_is_an_error_at_finish() {
        let mut buf = [0u8; 16];
        let mut w = Writer::new(&mut buf);
        let ghost = w.new_label();
        w.emit(&[0xeb]).unwrap();
        w.rel8(ghost).unwrap();
        let err = w.finish().unwrap_err();
        assert!(
            matches!(err, WriterError::Unresolved(n) if n == ghost.0),
            "{err:?}"
        );
    }

    #[test]
    fn binding_one_label_twice_is_an_error() {
        let mut buf = [0u8; 16];
        let mut w = Writer::new(&mut buf);
        let l = w.new_label();
        w.bind(l).unwrap();
        let err = w.bind(l).unwrap_err();
        assert!(
            matches!(err, WriterError::AlreadyBound(n) if n == l.0),
            "{err:?}"
        );
    }

    #[test]
    fn writing_after_finish_is_refused() {
        let mut buf = [0u8; 16];
        let mut w = Writer::new(&mut buf);
        w.emit(&[0xc3]).unwrap();
        let code = w.finish().unwrap().to_vec();
        assert_eq!(code, &[0xc3]);
        assert_eq!(w.emit(&[0x90]), Err(WriterError::Sealed));
        let l = w.new_label();
        assert_eq!(w.bind(l), Err(WriterError::Sealed));
        assert_eq!(w.rel8(l), Err(WriterError::Sealed));
        assert_eq!(w.rel32(l), Err(WriterError::Sealed));
        // finish is idempotent after success.
        assert_eq!(w.finish().unwrap(), &[0xc3]);
    }

    #[test]
    fn a_buffer_that_runs_out_reports_no_room_before_any_byte_goes_in() {
        let mut buf = [0u8; 3];
        let mut w = Writer::new(&mut buf);
        assert_eq!(
            w.emit(&[1, 2, 3, 4]),
            Err(WriterError::NoRoom { needed: 4, left: 3 })
        );
        assert_eq!(w.offset(), 0);
        w.emit(&[1, 2, 3]).unwrap();
        let l = w.new_label();
        assert_eq!(w.rel8(l), Err(WriterError::NoRoom { needed: 1, left: 0 }));
        assert_eq!(w.offset(), 3);
    }

    #[test]
    fn a_label_from_another_writer_is_rejected_as_unknown() {
        let mut buf_a = [0u8; 16];
        let mut a = Writer::new(&mut buf_a);
        let foreign = a.new_label();
        let mut buf_b = [0u8; 16];
        let mut b = Writer::new(&mut buf_b);
        assert_eq!(b.bind(foreign), Err(WriterError::UnknownLabel(foreign.0)));
        assert_eq!(b.rel8(foreign), Err(WriterError::UnknownLabel(foreign.0)));
        assert_eq!(b.rel32(foreign), Err(WriterError::UnknownLabel(foreign.0)));
    }
}
