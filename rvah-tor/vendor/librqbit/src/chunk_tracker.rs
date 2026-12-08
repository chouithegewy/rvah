use std::{collections::HashSet, ops::Range};

use anyhow::Context;
use buffers::ByteBuf;
use librqbit_core::lengths::{ChunkInfo, Lengths, ValidPieceIndex};
use peer_binary_protocol::Piece;
use tracing::{debug, trace};

use crate::{
    bitv::{BitV, BoxBitV},
    file_info::FileInfo,
    type_aliases::{BF, BS, FileInfos, FilePriorities},
};

pub struct ChunkTracker {
    // This forms the basis of a "queue" to pull from.
    // It's set to 1 if we need a piece, but the moment we start requesting a peer,
    // it's set to 0.
    //
    // Initially this is the opposite of "have", until we start making requests.
    // An in-flight request is not in in the queue, and not in "have".
    //
    // needed initial value = selected & !have
    queue_pieces: BF,

    // This has a bit set per each chunk (block) that we have written to the output file.
    // It doesn't mean it's valid yet. Used to track how much is left in each piece.
    chunk_status: BF,

    // These are the pieces that we actually have, fully checked and downloaded.
    have: BoxBitV,

    // The pieces that the user selected. This doesn't change unless update_only_files
    // was called.
    selected: BF,

    // The pieces the caller lets us fetch, on top of the file selection: a piece
    // is queued only if it is selected AND in here. None (the default) is no limit.
    // It does not change "selected", so it does not change hns or "finished".
    window: Option<BF>,

    // How many bytes do we have per each file.
    per_file_bytes: Vec<u64>,

    lengths: Lengths,

    // Quick to retrieve stats, that MUST be in sync with the BFs
    // above (have/selected).
    hns: HaveNeededSelected,
}

#[derive(Default, Debug, PartialEq, Eq, Clone, Copy)]
pub struct HaveNeededSelected {
    // How many bytes we have downloaded and verified.
    pub have_bytes: u64,
    // How many bytes do we need to download for selected to be
    // a subset of have.
    pub needed_bytes: u64,
    // How many bytes the user selected (by picking files).
    pub selected_bytes: u64,
}

impl HaveNeededSelected {
    pub const fn progress(&self) -> u64 {
        self.selected_bytes - self.needed_bytes
    }

    pub const fn total(&self) -> u64 {
        self.selected_bytes
    }

    pub const fn finished(&self) -> bool {
        self.needed_bytes == 0
    }
}

// Compute the have-status of chunks.
//
// Save as "have_pieces", but there's one bit per chunk (not per piece).
fn compute_chunk_have_status(lengths: &Lengths, have_pieces: &BS) -> anyhow::Result<BF> {
    if have_pieces.len() < lengths.total_pieces() as usize {
        anyhow::bail!(
            "bug: have_pieces.len() < lengths.total_pieces(); {} < {}",
            have_pieces.len(),
            lengths.total_pieces()
        );
    }

    let required_size = lengths.chunk_bitfield_bytes();
    let vec = vec![0u8; required_size];
    let mut chunk_bf = BF::from_boxed_slice(vec.into_boxed_slice());

    for piece in lengths.iter_piece_infos() {
        let chunks = lengths.chunks_per_piece(piece.piece_index) as usize;
        let offset = (lengths.default_chunks_per_piece() * piece.piece_index.get()) as usize;
        let range = offset..(offset + chunks);
        if have_pieces[piece.piece_index.get() as usize] {
            chunk_bf
                .get_mut(range.clone())
                .with_context(|| {
                    format!("bug in bitvec: error getting range {range:?} from chunk_bf")
                })?
                .fill(true);
        }
    }
    Ok(chunk_bf)
}

fn compute_queued_pieces_unchecked(have_pieces: &BS, selected_pieces: &BS) -> BF {
    // it's needed ONLY if it's selected and we don't have it.
    use core::ops::BitAnd;
    use core::ops::Not;

    have_pieces
        .to_bitvec()
        .not()
        .bitand(selected_pieces)
        .into_boxed_bitslice()
}

fn compute_queued_pieces(have_pieces: &BS, selected_pieces: &BS) -> anyhow::Result<BF> {
    if have_pieces.len() != selected_pieces.len() {
        anyhow::bail!(
            "have_pieces.len() != selected_pieces.len(), {} != {}",
            have_pieces.len(),
            selected_pieces.len()
        );
    }

    Ok(compute_queued_pieces_unchecked(
        have_pieces,
        selected_pieces,
    ))
}

pub(crate) fn compute_selected_pieces(
    lengths: &Lengths,
    only_files_is_empty_or_contains: impl Fn(usize) -> bool,
    file_infos: &FileInfos,
) -> BF {
    let mut bf = BF::from_boxed_slice(vec![0u8; lengths.piece_bitfield_bytes()].into_boxed_slice());
    for (_, fi) in file_infos
        .iter()
        .enumerate()
        .filter(|(_, fi)| !fi.attrs.padding)
        .filter(|(id, _)| only_files_is_empty_or_contains(*id))
    {
        if let Some(r) = bf.get_mut(fi.piece_range_usize()) {
            r.fill(true);
        }
    }
    bf
}

/// What ChunkTracker::forget_pieces() did.
#[derive(Debug, Default)]
pub struct Forgotten {
    /// The pieces no longer held, each once, in the order asked.
    pub forgotten: Vec<ValidPieceIndex>,
    /// Held pieces kept because a stream is reading them.
    pub refused: usize,
}

#[derive(Debug)]
pub enum ChunkMarkingResult {
    PreviouslyCompleted,
    NotCompleted,
    Completed,
}

impl ChunkTracker {
    pub fn new(
        // Have pieces are the ones we have already downloaded and verified.
        have_pieces: BoxBitV,
        // Selected pieces are the ones the user has selected
        selected_pieces: BF,
        lengths: Lengths,
        file_infos: &FileInfos,
    ) -> anyhow::Result<Self> {
        let needed_pieces = compute_queued_pieces(have_pieces.as_slice(), &selected_pieces)
            .context("error computing needed pieces")?;

        // TODO: ideally this needs to be a list based on needed files, e.g.
        // last needed piece for each file. But let's keep simple for now.

        let mut ct = Self {
            chunk_status: compute_chunk_have_status(&lengths, have_pieces.as_slice())
                .context("error computing chunk status")?,
            queue_pieces: needed_pieces,
            selected: selected_pieces,
            lengths,
            have: have_pieces,
            hns: HaveNeededSelected::default(),
            window: None,
            per_file_bytes: vec![0; file_infos.len()],
        };
        ct.recalculate_per_file_bytes(file_infos);
        ct.hns = ct.calc_hns();
        Ok(ct)
    }

    fn recalculate_per_file_bytes(&mut self, file_infos: &FileInfos) {
        for (slot, fi) in self.per_file_bytes.iter_mut().zip(file_infos.iter()) {
            *slot = fi
                .piece_range
                .clone()
                .filter(|p| self.have.as_slice()[*p as usize])
                .map(|id| {
                    self.lengths
                        .size_of_piece_in_file(id, fi.offset_in_torrent, fi.len)
                })
                .sum();
        }
    }

    pub fn get_lengths(&self) -> &Lengths {
        &self.lengths
    }

    pub fn get_have_pieces(&self) -> &dyn BitV {
        &*self.have
    }

    pub fn get_have_pieces_mut(&mut self) -> &mut dyn BitV {
        &mut *self.have
    }

    pub fn reserve_needed_piece(&mut self, index: ValidPieceIndex) {
        self.queue_pieces.set(index.get() as usize, false)
    }

    pub fn get_hns(&self) -> &HaveNeededSelected {
        &self.hns
    }

    fn calc_hns(&self) -> HaveNeededSelected {
        let mut hns = HaveNeededSelected::default();
        for piece in self.lengths.iter_piece_infos() {
            let id = piece.piece_index.get() as usize;
            let len = piece.len as u64;
            let is_have = self.have.as_slice()[id];
            let is_selected = self.selected[id];
            let is_needed = is_selected && !is_have;
            hns.have_bytes += len * (is_have as u64);
            hns.selected_bytes += len * (is_selected as u64);
            hns.needed_bytes += len * (is_needed as u64);
        }
        hns
    }

    pub(crate) fn iter_queued_pieces<'a>(
        &'a self,
        file_priorities: &'a FilePriorities,
        file_infos: &'a FileInfos,
    ) -> impl Iterator<Item = ValidPieceIndex> + 'a {
        file_priorities
            .iter()
            .filter_map(|p| Some((*p, file_infos.get(*p)?)))
            .filter(|(id, f)| self.per_file_bytes[*id] != f.len)
            .flat_map(|(_id, f)| f.iter_piece_priorities())
            .filter(|id| self.queue_pieces[*id])
            .filter_map(|id| id.try_into().ok())
            .filter_map(|id| self.lengths.validate_piece_index(id))
    }

    pub(crate) fn is_piece_have(&self, id: ValidPieceIndex) -> bool {
        self.have.as_slice()[id.get() as usize]
    }

    pub fn mark_piece_broken_if_not_have(&mut self, index: ValidPieceIndex) {
        if self
            .have
            .as_slice()
            .get(index.get() as usize)
            .map(|r| *r)
            .unwrap_or_default()
        {
            return;
        }
        debug!("marking piece={} as broken", index);
        // Outside the window its partial data is dropped, but it is not fetched again.
        if self.is_in_window(index) {
            self.queue_pieces.set(index.get() as usize, true);
        }
        if let Some(s) = self.chunk_status.get_mut(self.lengths.chunk_range(index)) {
            s.fill(false);
        }
    }

    /// Forget a verified piece, the reverse of mark_piece_downloaded(): it is no longer
    /// held, its blocks are not either, and it is queued again if selected and in the
    /// window. Returns false, changing nothing, if it was not held. Releasing its data
    /// is the caller's (TorrentStorage::release_piece).
    pub fn mark_piece_missing(&mut self, idx: ValidPieceIndex, file_infos: &FileInfos) -> bool {
        let id = idx.get() as usize;
        if !self.have.as_slice().get(id).is_some_and(|b| *b) {
            return false;
        }
        self.have.as_slice_mut().set(id, false);
        let len = self.lengths.piece_length(idx) as u64;
        self.hns.have_bytes -= len;
        if self.selected[id] {
            self.hns.needed_bytes += len;
        }
        for (slot, fi) in self.per_file_bytes.iter_mut().zip(file_infos.iter()) {
            if fi.piece_range.contains(&idx.get()) {
                *slot = slot.saturating_sub(self.lengths.size_of_piece_in_file(
                    idx.get(),
                    fi.offset_in_torrent,
                    fi.len,
                ));
            }
        }
        if self.selected[id] {
            // The one gate that queues a piece: only inside the window.
            self.mark_piece_broken_if_not_have(idx);
        } else if let Some(s) = self.chunk_status.get_mut(self.lengths.chunk_range(idx)) {
            s.fill(false);
        }
        true
    }

    /// Forget the held ones of `pieces` (torrent piece indices). An index past the
    /// torrent is an error, and then nothing is changed. Pieces not held are skipped;
    /// held pieces `being_read` says yes to are kept and counted as refused.
    pub fn forget_pieces(
        &mut self,
        pieces: &[u32],
        file_infos: &FileInfos,
        being_read: impl Fn(ValidPieceIndex) -> bool,
    ) -> anyhow::Result<Forgotten> {
        let valid = pieces
            .iter()
            .map(|p| {
                self.lengths.validate_piece_index(*p).with_context(|| {
                    format!(
                        "no piece {p}: the torrent has {}",
                        self.lengths.total_pieces()
                    )
                })
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        let mut out = Forgotten::default();
        let mut seen = std::collections::HashSet::new();
        for idx in valid {
            if !seen.insert(idx) {
                continue;
            }
            if !self.is_piece_have(idx) {
                continue;
            }
            if being_read(idx) {
                out.refused += 1;
                continue;
            }
            if self.mark_piece_missing(idx, file_infos) {
                out.forgotten.push(idx);
            }
        }
        Ok(out)
    }

    pub fn mark_piece_downloaded(&mut self, idx: ValidPieceIndex) {
        let id = idx.get() as usize;
        // While its hash was being checked the piece was neither in-flight nor have, and
        // anything that queues "selected and not have" - update_only_files() re-selecting
        // its file - queued it. A piece we have is not one a peer should be handed, so
        // whatever queued it in that window is undone here.
        self.queue_pieces.set(id, false);
        if !self.have.as_slice()[id] {
            self.have.as_slice_mut().set(id, true);
            let len = self.lengths.piece_length(idx) as u64;
            self.hns.have_bytes += len;
            if self.selected[id] {
                self.hns.needed_bytes -= len;
            }
        }
    }

    pub fn is_chunk_ready_to_upload(&self, chunk: &ChunkInfo) -> bool {
        self.have
            .as_slice()
            .get(chunk.piece_index.get() as usize)
            .map(|b| *b)
            .unwrap_or(false)
    }

    pub fn get_remaining_bytes(&self) -> u64 {
        self.hns.needed_bytes
    }

    // return true if the whole piece is marked downloaded
    pub fn mark_chunk_downloaded(
        &mut self,
        piece: &Piece<ByteBuf<'_>>,
    ) -> Option<ChunkMarkingResult> {
        let chunk_info = self.lengths.chunk_info_from_received_data(
            self.lengths.validate_piece_index(piece.index)?,
            piece.begin,
            piece.len().try_into().unwrap(),
        )?;
        let chunk_range = self.lengths.chunk_range(chunk_info.piece_index);
        let chunk_range = self.chunk_status.get_mut(chunk_range).unwrap();
        if chunk_range.all() {
            return Some(ChunkMarkingResult::PreviouslyCompleted);
        }
        chunk_range.set(chunk_info.chunk_index as usize, true);
        trace!(
            "piece={}, chunk_info={:?}, bits={:?}",
            piece.index, chunk_info, chunk_range,
        );

        if chunk_range.all() {
            return Some(ChunkMarkingResult::Completed);
        }
        Some(ChunkMarkingResult::NotCompleted)
    }

    pub fn update_only_files(
        &mut self,
        file_infos: &FileInfos,
        new_only_files: &HashSet<usize>,
    ) -> anyhow::Result<HaveNeededSelected> {
        let selected = compute_selected_pieces(
            &self.lengths,
            |idx| new_only_files.contains(&idx),
            file_infos,
        );
        let prev_selected = std::mem::replace(&mut self.selected, selected);

        // prev_selected=false and selected=true and have=false: requeue the piece
        {
            let mut b = BF::from_boxed_slice(
                vec![0u8; self.lengths.piece_bitfield_bytes()].into_boxed_slice(),
            );
            for idx in self
                .selected
                .iter_ones()
                .filter(|idx| !prev_selected[*idx] && !self.have.as_slice()[*idx])
            {
                b.set(idx, true);
            }

            for idx in b.iter_ones() {
                #[allow(clippy::cast_possible_truncation)]
                if let Some(idx) = self.lengths.validate_piece_index(idx as u32) {
                    self.mark_piece_broken_if_not_have(idx);
                }
            }
        }

        // selected=false, have=false: don't need the piece, and don't have it - cancel downloading it
        {
            // TODO: is there a better way to write this?
            // self.queue_pieces &= self.have | self.selected;
            let mut have_or_selected: BF = self.selected.clone();
            have_or_selected |= self.have.as_slice();
            self.queue_pieces &= have_or_selected;
        }

        self.hns = self.calc_hns();
        Ok(self.hns)
    }

    /// Limit fetching to these half-open ranges of torrent piece indices, replacing
    /// any previous window. Empty ranges add nothing, ends past the torrent are
    /// clamped, and no ranges at all means nothing may be fetched.
    ///
    /// Pieces that come into the window are queued if selected and missing; pieces
    /// that leave it are taken off the queue. Pieces held stay held. Pieces in
    /// flight are the caller's to release (PieceTracker::set_window).
    pub fn set_window(&mut self, ranges: &[Range<u32>]) {
        let total = self.lengths.total_pieces();
        let mut window =
            BF::from_boxed_slice(vec![0u8; self.lengths.piece_bitfield_bytes()].into_boxed_slice());
        for r in ranges {
            let (start, end) = (r.start.min(total) as usize, r.end.min(total) as usize);
            if let Some(s) = window.get_mut(start..end) {
                s.fill(true);
            }
        }
        let prev = self.window.replace(window);
        self.on_window_changed(prev.as_ref());
    }

    /// Remove the window: every selected piece may be fetched again.
    pub fn clear_window(&mut self) {
        let prev = self.window.take();
        self.on_window_changed(prev.as_ref());
    }

    pub fn has_window(&self) -> bool {
        self.window.is_some()
    }

    pub fn is_in_window(&self, index: ValidPieceIndex) -> bool {
        self.window
            .as_ref()
            .is_none_or(|w| w.get(index.get() as usize).is_some_and(|b| *b))
    }

    fn on_window_changed(&mut self, prev: Option<&BF>) {
        // Came into the window, selected, not held: queue it. A piece outside the
        // previous window was neither queued nor in flight.
        if let Some(prev) = prev {
            let came_in: Vec<usize> = self
                .selected
                .iter_ones()
                .filter(|idx| !prev[*idx] && !self.have.as_slice()[*idx])
                .filter(|idx| self.window.as_ref().is_none_or(|w| w[*idx]))
                .collect();
            for idx in came_in {
                #[allow(clippy::cast_possible_truncation)]
                if let Some(idx) = self.lengths.validate_piece_index(idx as u32) {
                    self.mark_piece_broken_if_not_have(idx);
                }
            }
        }
        // Outside the window: off the queue.
        if let Some(window) = &self.window {
            self.queue_pieces &= window.as_bitslice();
        }
    }

    pub(crate) fn get_selected_pieces(&self) -> &BF {
        &self.selected
    }

    pub fn is_file_finished(&self, file_info: &FileInfo) -> bool {
        self.have
            .as_slice()
            .get(file_info.piece_range_usize())
            .map(|r| r.all())
            .unwrap_or(true)
    }

    pub(crate) fn is_finished(&self) -> bool {
        self.get_hns().finished()
    }

    pub fn per_file_have_bytes(&self) -> &[u64] {
        &self.per_file_bytes
    }

    // Returns remaining bytes
    pub fn update_file_have_on_piece_completed(
        &mut self,
        piece_id: ValidPieceIndex,
        file_id: usize,
        file_info: &FileInfo,
    ) -> u64 {
        let diff_have = self.lengths.size_of_piece_in_file(
            piece_id.get(),
            file_info.offset_in_torrent,
            file_info.len,
        );
        self.per_file_bytes[file_id] += diff_have;
        file_info.len.saturating_sub(self.per_file_bytes[file_id])
    }
}

#[cfg(test)]
// One-range windows are spelled `&[a..b]`.
#[allow(clippy::single_range_in_vec_init)]
mod tests {
    use librqbit_core::{
        constants::CHUNK_SIZE,
        lengths::{Lengths, ValidPieceIndex},
    };
    use std::collections::HashSet;

    use crate::{
        bitv::BitV, chunk_tracker::HaveNeededSelected, file_info::FileInfo, type_aliases::BF,
    };

    use super::{ChunkTracker, compute_chunk_have_status};

    #[test]
    fn test_compute_chunk_status() {
        // Create the most obnoxious lengths, and ensure it doesn't break in that case.
        let piece_length = CHUNK_SIZE * 2 + 1;
        let l = Lengths::new(piece_length as u64 * 2 + 1, piece_length).unwrap();

        assert_eq!(l.total_pieces(), 3);
        assert_eq!(l.default_chunks_per_piece(), 3);
        assert_eq!(l.total_chunks(), 7);

        {
            let mut have_pieces =
                BF::from_boxed_slice(vec![u8::MAX; l.piece_bitfield_bytes()].into_boxed_slice());
            have_pieces.set(0, false);

            let chunks = compute_chunk_have_status(&l, &have_pieces).unwrap();
            assert!(!chunks[0]);
            assert!(!chunks[1]);
            assert!(!chunks[2]);
            assert!(chunks[3]);
            assert!(chunks[4]);
            assert!(chunks[5]);
            assert!(chunks[6]);
        }

        {
            let mut have_pieces =
                BF::from_boxed_slice(vec![u8::MAX; l.piece_bitfield_bytes()].into_boxed_slice());
            have_pieces.set(1, false);

            let chunks = compute_chunk_have_status(&l, &have_pieces).unwrap();
            dbg!(&chunks);
            assert!(chunks[0]);
            assert!(chunks[1]);
            assert!(chunks[2]);
            assert!(!chunks[3]);
            assert!(!chunks[4]);
            assert!(!chunks[5]);
            assert!(chunks[6]);
        }

        {
            let mut have_pieces =
                BF::from_boxed_slice(vec![u8::MAX; l.piece_bitfield_bytes()].into_boxed_slice());
            have_pieces.set(2, false);

            let chunks = compute_chunk_have_status(&l, &have_pieces).unwrap();
            dbg!(&chunks);
            assert!(chunks[0]);
            assert!(chunks[1]);
            assert!(chunks[2]);
            assert!(chunks[3]);
            assert!(chunks[4]);
            assert!(chunks[5]);
            assert!(!chunks[6]);
        }

        {
            // A more reasonable case.
            let piece_length = CHUNK_SIZE * 2;
            let l = Lengths::new(piece_length as u64 * 2 + 1, piece_length).unwrap();

            assert_eq!(l.total_pieces(), 3);
            assert_eq!(l.default_chunks_per_piece(), 2);
            assert_eq!(l.total_chunks(), 5);

            {
                let mut have_pieces = BF::from_boxed_slice(
                    vec![u8::MAX; l.piece_bitfield_bytes()].into_boxed_slice(),
                );
                have_pieces.set(1, false);

                let chunks = compute_chunk_have_status(&l, &have_pieces).unwrap();
                dbg!(&chunks);
                assert!(chunks[0]);
                assert!(chunks[1]);
                assert!(!chunks[2]);
                assert!(!chunks[3]);
                assert!(chunks[4]);
            }

            {
                let mut have_pieces = BF::from_boxed_slice(
                    vec![u8::MAX; l.piece_bitfield_bytes()].into_boxed_slice(),
                );
                have_pieces.set(2, false);

                let chunks = compute_chunk_have_status(&l, &have_pieces).unwrap();
                dbg!(&chunks);
                assert!(chunks[0]);
                assert!(chunks[1]);
                assert!(chunks[2]);
                assert!(chunks[3]);
                assert!(!chunks[4]);
            }
        }
    }

    #[test]
    fn test_update_only_files() {
        let piece_len = CHUNK_SIZE * 2 + 1;
        let total_len = piece_len as u64 * 2 + 1;
        let l = Lengths::new(total_len, piece_len).unwrap();
        assert_eq!(l.total_pieces(), 3);
        assert_eq!(l.total_chunks(), 7);

        let all_files = vec![
            FileInfo {
                relative_filename: "0".into(),
                offset_in_torrent: 0,
                piece_range: 0..1,
                len: piece_len as u64,
                attrs: Default::default(),
            },
            FileInfo {
                relative_filename: "1".into(),
                offset_in_torrent: piece_len as u64,
                piece_range: 1..2,
                len: 1,
                attrs: Default::default(),
            },
            FileInfo {
                relative_filename: "2".into(),
                offset_in_torrent: piece_len as u64 + 1,
                piece_range: 1..1,
                len: 0,
                attrs: Default::default(),
            },
            FileInfo {
                relative_filename: "3".into(),
                offset_in_torrent: piece_len as u64 + 1,
                piece_range: 1..3,
                len: piece_len as u64,
                attrs: Default::default(),
            },
        ];

        let bf_len = l.piece_bitfield_bytes();
        let initial_have = BF::from_boxed_slice(vec![0u8; bf_len].into_boxed_slice());
        let initial_selected = {
            let mut bf = BF::from_boxed_slice(vec![0u8; bf_len].into_boxed_slice());
            bf.get_mut(0..3).unwrap().fill(true);
            bf
        };

        // Initially, we need all files and all pieces.
        let mut ct = ChunkTracker::new(
            initial_have.clone().into_dyn(),
            initial_selected.clone(),
            l,
            &Default::default(),
        )
        .unwrap();

        // Select all file, no changes.
        assert_eq!(
            ct.update_only_files(&all_files, &HashSet::from_iter([0, 1, 2, 3]))
                .unwrap(),
            HaveNeededSelected {
                have_bytes: 0,
                selected_bytes: total_len,
                needed_bytes: total_len,
            }
        );
        assert_eq!(ct.have.as_slice(), initial_have.as_bitslice());
        assert_eq!(ct.queue_pieces, initial_selected);

        // Select only the first file.
        println!("Select only the first file.");
        assert_eq!(
            ct.update_only_files(&all_files, &HashSet::from_iter([0]))
                .unwrap(),
            HaveNeededSelected {
                have_bytes: 0,
                selected_bytes: all_files[0].len,
                needed_bytes: all_files[0].len,
            }
        );
        assert!(ct.queue_pieces[0]);
        assert!(!ct.queue_pieces[1]);
        assert!(!ct.queue_pieces[2]);

        // Select only the second file.
        assert_eq!(
            ct.update_only_files(&all_files, &HashSet::from_iter([1]))
                .unwrap(),
            HaveNeededSelected {
                have_bytes: 0,
                selected_bytes: piece_len as u64,
                needed_bytes: piece_len as u64,
            }
        );
        assert!(!ct.queue_pieces[0]);
        assert!(ct.queue_pieces[1]);
        assert!(!ct.queue_pieces[2]);

        // Select only the third file (zero sized one!).
        assert_eq!(
            ct.update_only_files(&all_files, &HashSet::from_iter([2]))
                .unwrap(),
            HaveNeededSelected {
                have_bytes: 0,
                selected_bytes: 0,
                needed_bytes: 0,
            }
        );
        assert!(!ct.queue_pieces[0]);
        assert!(!ct.queue_pieces[1]);
        assert!(!ct.queue_pieces[2]);

        // Select only the fourth file.
        assert_eq!(
            ct.update_only_files(&all_files, &HashSet::from_iter([3]))
                .unwrap(),
            HaveNeededSelected {
                have_bytes: 0,
                selected_bytes: (piece_len + 1) as u64,
                needed_bytes: (piece_len + 1) as u64,
            }
        );
        assert!(!ct.queue_pieces[0]);
        assert!(ct.queue_pieces[1]);
        assert!(ct.queue_pieces[2]);

        // Select first and last file
        assert_eq!(
            ct.update_only_files(&all_files, &HashSet::from_iter([0, 3]))
                .unwrap(),
            HaveNeededSelected {
                have_bytes: 0,
                selected_bytes: all_files[0].len + all_files[3].len + 1,
                needed_bytes: all_files[0].len + all_files[3].len + 1,
            }
        );
        assert!(ct.queue_pieces[0]);
        assert!(ct.queue_pieces[1]);
        assert!(ct.queue_pieces[2]);

        // Select all files
        assert_eq!(
            ct.update_only_files(&all_files, &HashSet::from_iter([0, 1, 2, 3]))
                .unwrap(),
            HaveNeededSelected {
                have_bytes: 0,
                selected_bytes: total_len,
                needed_bytes: total_len
            }
        );
        assert!(ct.queue_pieces[0]);
        assert!(ct.queue_pieces[1]);
        assert!(ct.queue_pieces[2]);
    }

    // Between its last chunk arriving and its hash passing, a piece is neither queued,
    // in-flight nor have. update_only_files() sees "selected and not have" and queues it,
    // and the hash then passes: without this, the piece is have AND queued, and the next
    // peer to ask is handed a piece we have.
    #[test]
    fn test_a_piece_queued_during_its_hash_check_is_dequeued_when_it_passes() {
        let piece_len = CHUNK_SIZE * 2;
        let l = Lengths::new(piece_len as u64 * 3, piece_len).unwrap();
        let files = vec![FileInfo {
            relative_filename: "0".into(),
            offset_in_torrent: 0,
            piece_range: 0..3,
            len: piece_len as u64 * 3,
            attrs: Default::default(),
        }];
        let bf_len = l.piece_bitfield_bytes();
        let have = BF::from_boxed_slice(vec![0u8; bf_len].into_boxed_slice());
        let mut selected = BF::from_boxed_slice(vec![0u8; bf_len].into_boxed_slice());
        selected.get_mut(0..3).unwrap().fill(true);
        let mut ct = ChunkTracker::new(have.into_dyn(), selected, l, &files).unwrap();
        let p0 = l.validate_piece_index(0).unwrap();

        // A peer takes the piece, delivers all of it, and the hash check starts: it is
        // out of the queue and, in the real thing, just out of the in-flight map too.
        ct.reserve_needed_piece(p0);
        assert!(!ct.queue_pieces[0]);

        // Meanwhile the user deselects the file and selects it again.
        ct.update_only_files(&files, &HashSet::new()).unwrap();
        ct.update_only_files(&files, &HashSet::from_iter([0]))
            .unwrap();
        assert!(ct.queue_pieces[0]);

        // The hash passes.
        ct.mark_piece_downloaded(p0);
        assert!(ct.is_piece_have(p0));
        assert!(
            !ct.queue_pieces[0],
            "a piece we have is still queued, so a second peer will download it again"
        );
    }

    // One file of `pieces` pieces of two chunks each, nothing held, all selected.
    fn tracker_with_pieces(pieces: u32) -> ChunkTracker {
        tracker_with_files(&[pieces], &[0])
    }

    fn files_of(pieces_per_file: &[u32]) -> Vec<FileInfo> {
        let piece_len = (CHUNK_SIZE * 2) as u64;
        let mut start = 0;
        pieces_per_file
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let fi = FileInfo {
                    relative_filename: i.to_string().into(),
                    offset_in_torrent: start as u64 * piece_len,
                    piece_range: start..start + n,
                    len: *n as u64 * piece_len,
                    attrs: Default::default(),
                };
                start += n;
                fi
            })
            .collect()
    }

    // Files of the given piece counts, back to back; only `selected_files` selected.
    fn tracker_with_files(pieces_per_file: &[u32], selected_files: &[usize]) -> ChunkTracker {
        let total: u32 = pieces_per_file.iter().sum();
        let l = Lengths::new((CHUNK_SIZE * 2) as u64 * total as u64, CHUNK_SIZE * 2).unwrap();
        let files = files_of(pieces_per_file);
        let selected =
            super::compute_selected_pieces(&l, |id| selected_files.contains(&id), &files);
        let have = BF::from_boxed_slice(vec![0u8; l.piece_bitfield_bytes()].into_boxed_slice());
        ChunkTracker::new(have.into_dyn(), selected, l, &files).unwrap()
    }

    // The queue, in piece order.
    fn queued(ct: &ChunkTracker) -> Vec<u32> {
        ct.queue_pieces
            .iter_ones()
            .map(|i| u32::try_from(i).unwrap())
            .collect()
    }

    fn hold(ct: &mut ChunkTracker, piece: u32) {
        let p = ct.get_lengths().validate_piece_index(piece).unwrap();
        ct.reserve_needed_piece(p);
        ct.mark_piece_downloaded(p);
    }

    #[test]
    fn pieces_outside_the_window_are_not_queued() {
        let mut ct = tracker_with_pieces(100);
        ct.set_window(&[10..20, 90..100]);
        assert_eq!(queued(&ct), (10..20).chain(90..100).collect::<Vec<_>>());
    }

    #[test]
    fn moving_the_window_requeues_only_missing_pieces() {
        let mut ct = tracker_with_pieces(100);
        ct.set_window(&[0..5]);
        hold(&mut ct, 12);
        ct.set_window(&[10..15]);
        assert_eq!(queued(&ct), vec![10, 11, 13, 14]);
    }

    #[test]
    fn the_window_intersects_the_file_selection() {
        // File 0 is pieces 0..50 and selected; file 1 is pieces 50..100 and not.
        let mut ct = tracker_with_files(&[50, 50], &[0]);
        ct.set_window(&[40..60]);
        assert_eq!(queued(&ct), (40..50).collect::<Vec<_>>());
    }

    #[test]
    fn an_empty_window_queues_nothing() {
        let mut ct = tracker_with_pieces(100);
        ct.set_window(&[]);
        assert_eq!(queued(&ct), Vec::<u32>::new());
        // Empty ranges are no pieces either; out-of-range ones are clamped.
        ct.set_window(&[5..5, 98..1000]);
        assert_eq!(queued(&ct), vec![98, 99]);
    }

    #[test]
    fn clearing_the_window_restores_the_previous_queue() {
        let mut ct = tracker_with_pieces(10);
        hold(&mut ct, 3);
        let before = queued(&ct);
        ct.set_window(&[0..2]);
        assert_eq!(queued(&ct), vec![0, 1]);
        ct.clear_window();
        assert_eq!(queued(&ct), before);
    }

    #[test]
    fn a_piece_that_fails_outside_the_window_is_not_requeued() {
        let mut ct = tracker_with_pieces(10);
        let p = ct.get_lengths().validate_piece_index(7).unwrap();
        ct.reserve_needed_piece(p);
        ct.set_window(&[0..2]);
        ct.mark_piece_broken_if_not_have(p);
        assert_eq!(queued(&ct), vec![0, 1]);
    }

    fn piece_len() -> u64 {
        (CHUNK_SIZE * 2) as u64
    }

    // Only the index matters to the tracker; any lengths long enough validate it.
    fn piece(id: u32) -> ValidPieceIndex {
        Lengths::new(piece_len() * 1000, CHUNK_SIZE * 2)
            .unwrap()
            .validate_piece_index(id)
            .unwrap()
    }

    fn mark_have(ct: &mut ChunkTracker, id: u32) {
        hold(ct, id)
    }

    fn is_have(ct: &ChunkTracker, id: u32) -> bool {
        ct.get_have_pieces().as_slice()[id as usize]
    }

    #[test]
    fn a_forgotten_piece_is_missing_and_queued_again() {
        let mut ct = tracker_with_pieces(10);
        ct.set_window(&[0..10]);
        mark_have(&mut ct, 3);
        let before = ct.get_hns().have_bytes;
        ct.mark_piece_missing(piece(3), &files_of(&[10]));
        assert!(!is_have(&ct, 3));
        assert!(queued(&ct).contains(&3));
        assert_eq!(ct.get_hns().have_bytes, before - piece_len());
        // Selected, so needed again; and its file is one piece short.
        assert_eq!(ct.get_hns().needed_bytes, 10 * piece_len());
        assert_eq!(ct.per_file_have_bytes(), &[0]);
        // Its blocks are not held either: the next download starts from scratch.
        assert!(!ct.chunk_status[ct.lengths.chunk_range(piece(3))].any());
    }

    #[test]
    fn forgetting_a_piece_we_do_not_have_changes_nothing() {
        let mut ct = tracker_with_pieces(10);
        mark_have(&mut ct, 2);
        // Piece 3 is not held; it is queued already.
        let (hns, queue, files) = (
            *ct.get_hns(),
            queued(&ct),
            ct.per_file_have_bytes().to_vec(),
        );
        assert!(!ct.mark_piece_missing(piece(3), &files_of(&[10])));
        assert_eq!(*ct.get_hns(), hns);
        assert_eq!(queued(&ct), queue);
        assert_eq!(ct.per_file_have_bytes(), files);
        // In flight (reserved, so out of the queue): not held, so not touched.
        ct.reserve_needed_piece(piece(4));
        let queue = queued(&ct);
        assert!(!ct.mark_piece_missing(piece(4), &files_of(&[10])));
        assert_eq!(queued(&ct), queue);
        assert_eq!(*ct.get_hns(), hns);
    }

    #[test]
    fn a_piece_outside_the_window_is_forgotten_but_not_queued() {
        let mut ct = tracker_with_pieces(10);
        mark_have(&mut ct, 7);
        ct.set_window(&[0..2]);
        let before = ct.get_hns().have_bytes;
        assert!(ct.mark_piece_missing(piece(7), &files_of(&[10])));
        assert!(!is_have(&ct, 7));
        assert_eq!(queued(&ct), vec![0, 1]);
        assert_eq!(ct.get_hns().have_bytes, before - piece_len());
        // The window coming over it queues it again.
        ct.set_window(&[0..10]);
        assert!(queued(&ct).contains(&7));
    }

    #[test]
    fn a_piece_not_selected_is_forgotten_but_not_queued() {
        // File 0 is pieces 0..5 and selected; file 1 is pieces 5..10 and not.
        let mut ct = tracker_with_files(&[5, 5], &[0]);
        mark_have(&mut ct, 6);
        let hns = *ct.get_hns();
        assert!(ct.mark_piece_missing(piece(6), &files_of(&[5, 5])));
        assert!(!queued(&ct).contains(&6));
        assert_eq!(ct.get_hns().have_bytes, hns.have_bytes - piece_len());
        assert_eq!(ct.get_hns().needed_bytes, hns.needed_bytes);
        assert_eq!(ct.per_file_have_bytes(), &[0, 0]);
    }

    #[test]
    fn a_piece_spanning_two_files_adjusts_both_files_bytes() {
        // Three pieces; file 0 is the first piece and a half, file 1 the rest, so
        // piece 1 is half in each.
        let pl = piece_len();
        let l = Lengths::new(pl * 3, CHUNK_SIZE * 2).unwrap();
        let files = vec![
            FileInfo {
                relative_filename: "0".into(),
                offset_in_torrent: 0,
                piece_range: 0..2,
                len: pl + pl / 2,
                attrs: Default::default(),
            },
            FileInfo {
                relative_filename: "1".into(),
                offset_in_torrent: pl + pl / 2,
                piece_range: 1..3,
                len: pl + pl / 2,
                attrs: Default::default(),
            },
        ];
        let selected = super::compute_selected_pieces(&l, |_| true, &files);
        let have = BF::from_boxed_slice(vec![0u8; l.piece_bitfield_bytes()].into_boxed_slice());
        let mut ct = ChunkTracker::new(have.into_dyn(), selected, l, &files).unwrap();
        for p in 0..3 {
            mark_have(&mut ct, p);
            for (id, fi) in files.iter().enumerate() {
                if fi.piece_range.contains(&p) {
                    ct.update_file_have_on_piece_completed(piece(p), id, fi);
                }
            }
        }
        assert_eq!(ct.per_file_have_bytes(), &[pl + pl / 2, pl + pl / 2]);
        assert!(ct.mark_piece_missing(piece(1), &files));
        assert_eq!(ct.per_file_have_bytes(), &[pl, pl]);
        assert!(!ct.is_file_finished(&files[0]));
        assert!(!ct.is_file_finished(&files[1]));
    }

    #[test]
    fn forgetting_twice_is_idempotent() {
        let mut ct = tracker_with_pieces(10);
        mark_have(&mut ct, 3);
        mark_have(&mut ct, 4);
        assert!(ct.mark_piece_missing(piece(3), &files_of(&[10])));
        let (hns, queue, files) = (
            *ct.get_hns(),
            queued(&ct),
            ct.per_file_have_bytes().to_vec(),
        );
        assert!(!ct.mark_piece_missing(piece(3), &files_of(&[10])));
        assert_eq!(*ct.get_hns(), hns);
        assert_eq!(queued(&ct), queue);
        assert_eq!(ct.per_file_have_bytes(), files);
        assert!(is_have(&ct, 4));
    }

    #[test]
    fn forgetting_out_of_range_is_an_error_and_changes_nothing() {
        let mut ct = tracker_with_pieces(10);
        mark_have(&mut ct, 3);
        let (hns, queue) = (*ct.get_hns(), queued(&ct));
        let files = files_of(&[10]);
        assert!(ct.forget_pieces(&[3, 10], &files, |_| false).is_err());
        assert!(is_have(&ct, 3));
        assert_eq!(*ct.get_hns(), hns);
        assert_eq!(queued(&ct), queue);
    }

    #[test]
    fn forgetting_skips_missing_pieces_and_refuses_pieces_being_read() {
        let mut ct = tracker_with_pieces(10);
        for p in [1, 2, 3, 4] {
            mark_have(&mut ct, p);
        }
        // 2 and 3 are under a stream; 5 is not held; 1 is listed twice.
        let f = ct
            .forget_pieces(&[1, 1, 2, 3, 4, 5], &files_of(&[10]), |p| {
                matches!(p.get(), 2 | 3)
            })
            .unwrap();
        assert_eq!(
            f.forgotten.iter().map(|p| p.get()).collect::<Vec<_>>(),
            vec![1, 4]
        );
        assert_eq!(f.refused, 2);
        assert!(!is_have(&ct, 1) && is_have(&ct, 2) && is_have(&ct, 3) && !is_have(&ct, 4));
    }
}
