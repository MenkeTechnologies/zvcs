use crate::multi_index;

mod error {
    /// The error returned by [`crate::multi_index::write_from_index_paths()`].
    #[derive(Debug, thiserror::Error)]
    #[expect(missing_docs)]
    pub enum Error {
        #[error(transparent)]
        Io(#[from] gix_hash::io::Error),
        #[error("Interrupted")]
        Interrupted,
        #[error(transparent)]
        OpenIndex(#[from] crate::index::init::Error),
    }
}
pub use error::Error;

/// An entry suitable for sorting and writing
pub(crate) struct Entry {
    pub(crate) id: gix_hash::ObjectId,
    pub(crate) pack_index: u32,
    pub(crate) pack_offset: crate::data::Offset,
    /// `p->mtime` in whole seconds, or 0 for an entry copied out of an existing
    /// multi-index. Used for sorting in case of duplicates.
    pack_mtime: u64,
    /// Whether the entry was read from the preferred pack's own index.
    preferred: bool,
}

/// What `write_midx_internal()` has in `struct write_midx_context` when it gets
/// to `compute_sorted_entries()` (midx-write.c:393-450, v2.56.0).
pub struct Sources<'a> {
    /// `ctx.m`: the multi-index whose packs and entries are carried forward
    /// without opening the indices of its packs, and the directory they are in.
    pub existing: Option<(&'a multi_index::File, &'a std::path::Path)>,
    /// The `.idx` names of `existing` that are left out of the new file
    /// (`packs_to_drop`). No entry of `existing` may refer to them.
    pub dropped: &'a [std::path::PathBuf],
    /// The indices of the packs `existing` does not have, in the order git
    /// numbered them, which decides between copies of one object in packs of
    /// the same age.
    pub index_paths: Vec<std::path::PathBuf>,
    /// The `.idx` file name of the pack whose copy of an object always wins.
    pub preferred_index_name: Option<std::ffi::OsString>,
}

/// Options for use in [`multi_index::write_from_index_paths()`].
pub struct Options {
    /// The kind of hash to use for objects and to expect in the input files.
    pub object_hash: gix_hash::Kind,
    /// When set, plan the `RIDX` and `BTMP` chunks that a multi-pack `.bitmap`
    /// is read alongside, and compute the pseudo-pack order they encode.
    ///
    /// git adds both chunks together, for `MIDX_WRITE_REV_INDEX` or
    /// `MIDX_WRITE_BITMAP` (midx-write.c:1674-1682, v2.55.0), and `--bitmap`
    /// sets both bits at once.
    pub bitmap_order: Option<BitmapOrder>,
}

/// Which pack `midx_pack_order()` sorts ahead of the others.
///
/// git picks one whenever it writes the reverse-index chunks: the pack named by
/// `--preferred-pack`, else the oldest by mtime, "to ensure that the pack from
/// which the first object is selected in pseudo pack-order has all of its
/// objects selected from that pack (and not another pack containing a
/// duplicate)" (midx-write.c:1458-1497, v2.55.0). `None` is git's
/// `NO_PREFERRED_PACK`, which leaves every entry demoted equally.
///
/// The same pack wins a tie between two copies of one object
/// (`midx_oid_compare()`, midx-write.c:203-224).
pub struct BitmapOrder {
    /// The `.idx` file name of the preferred pack, matched against the sorted
    /// index names this writer builds the `PNAM` chunk from.
    pub preferred_index_name: Option<std::ffi::OsString>,
}

/// One object as the multi-index records it, in the lexicographic order the
/// `OIDL` chunk stores.
///
/// Handed back so a caller that goes on to write a multi-pack `.bitmap` can
/// address the same objects the file does without re-reading it.
#[derive(Debug, Clone)]
pub struct EntryInfo {
    /// The object's id.
    pub id: gix_hash::ObjectId,
    /// Which pack holds it, as an index into the sorted `PNAM` list.
    pub pack_index: u32,
    /// Its offset in that pack.
    pub pack_offset: crate::data::Offset,
}

/// The result of [`multi_index::write_from_index_paths()`].
pub struct Outcome {
    /// The calculated multi-index checksum of the file at `multi_index_path`.
    pub multi_index_checksum: gix_hash::ObjectId,
    /// Every object the multi-index holds, in `OIDL` order.
    pub entries: Vec<EntryInfo>,
    /// `midx_pack_order()`: for each position in pseudo-pack order, the
    /// position the object has in [`Outcome::entries`]. Empty unless
    /// [`Options::bitmap_order`] asked for it.
    pub pack_order: Vec<u32>,
}

/// `midx_pack_order()` (midx-write.c:659-703, v2.55.0).
///
/// `placement` is `(pack index, offset in that pack)` per object, in the
/// multi-index's lexicographic order. Sorts those by
/// `(preferred-demoted pack, offset)` and answers with the resulting
/// permutation — the `RIDX` chunk — plus, per pack, where its first object
/// landed and how many it contributed, which is the `BTMP` chunk.
pub fn pack_order(
    placement: &[(u32, crate::data::Offset)],
    preferred_pack: Option<u32>,
    num_packs: usize,
) -> (Vec<u32>, Vec<(u32, u32)>) {
    // ```c
    // data[i].pack = midx_pack_perm(ctx, e->pack_int_id);
    // if (!e->preferred || ctx->compact)
    //         data[i].pack |= (1U << 31);
    // ```
    //
    // The high bit is the whole mechanism: an entry from the preferred pack
    // keeps its small key and therefore sorts ahead of every entry that does
    // not, whichever pack those came from.
    const DEMOTED: u32 = 1 << 31;
    let mut data: Vec<(u32, crate::data::Offset, u32)> = placement
        .iter()
        .enumerate()
        .map(|(at, (pack_index, pack_offset))| {
            let key = if Some(*pack_index) == preferred_pack {
                *pack_index
            } else {
                *pack_index | DEMOTED
            };
            (key, *pack_offset, at as u32)
        })
        .collect();
    // `midx_pack_order_cmp()` compares pack then offset and nothing else. Two
    // entries can only tie on both when they are the same object in the same
    // pack, which the deduplication above has already ruled out, so the order
    // is total and git's unstable `QSORT` cannot disagree with this one.
    data.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut order = Vec::with_capacity(data.len());
    let mut positions: Vec<Option<u32>> = vec![None; num_packs];
    let mut counts: Vec<u32> = vec![0; num_packs];
    for (at, (key, _, entry)) in data.iter().enumerate() {
        let pack = (key & !DEMOTED) as usize;
        if positions[pack].is_none() {
            positions[pack] = Some(at as u32);
        }
        counts[pack] += 1;
        order.push(*entry);
    }
    // "if (pack->bitmap_pos == BITMAP_POS_UNKNOWN) pack->bitmap_pos = 0;" — a
    // pack that contributed nothing still gets a row, and it names position
    // zero rather than the sentinel.
    let per_pack = positions
        .into_iter()
        .zip(counts)
        .map(|(position, count)| (position.unwrap_or(0), count))
        .collect();
    (order, per_pack)
}

/// The progress ids used in [`crate::multi_index::write_from_index_paths()`].
///
/// Use this information to selectively extract the progress of interest in case the parent application has custom visualization.
#[derive(Debug, Copy, Clone)]
pub enum ProgressId {
    /// Counts each path in the input set whose entries we enumerate and write into the multi-index
    FromPathsCollectingEntries,
    /// The amount of bytes written as part of the multi-index.
    BytesWritten,
}

impl From<ProgressId> for gix_features::progress::Id {
    fn from(v: ProgressId) -> Self {
        match v {
            ProgressId::FromPathsCollectingEntries => *b"MPCE",
            ProgressId::BytesWritten => *b"MPBW",
        }
    }
}

impl<T> multi_index::File<T> {
    pub(crate) const SIGNATURE: &'static [u8] = b"MIDX";
    pub(crate) const HEADER_LEN: usize = 4 /*signature*/ +
        1 /*version*/ +
        1 /*object id version*/ +
        1 /*num chunks */ +
        1 /*num base files */ +
        4 /*num pack files*/;
}

pub(super) mod function {
    use std::{
        path::PathBuf,
        sync::atomic::{AtomicBool, Ordering},
        time::{Instant, SystemTime, UNIX_EPOCH},
    };

    use gix_features::progress::{Count, DynNestedProgress, Progress};

    use crate::{MMap, multi_index};

    use super::{Entry, Error, Options, Outcome, ProgressId, Sources};

    /// Create a new multi-index file for writing to `out` from the pack index files at `index_paths`.
    ///
    /// Progress is sent to `progress` and interruptions checked via `should_interrupt`.
    pub fn write_from_index_paths(
        mut index_paths: Vec<PathBuf>,
        out: &mut dyn std::io::Write,
        progress: &mut dyn DynNestedProgress,
        should_interrupt: &AtomicBool,
        Options {
            object_hash,
            bitmap_order,
        }: Options,
    ) -> Result<Outcome, Error> {
        index_paths.sort();
        let sources = Sources {
            existing: None,
            dropped: &[],
            index_paths,
            preferred_index_name: bitmap_order.as_ref().and_then(|order| order.preferred_index_name.clone()),
        };
        write_from_sources(sources, out, progress, should_interrupt, object_hash, bitmap_order.is_some())
    }

    /// `p->mtime` of the pack beside `index`, whole seconds as `st_mtime` is.
    fn pack_mtime(index: &std::path::Path) -> u64 {
        index
            .with_extension("pack")
            .metadata()
            .or_else(|_| index.metadata())
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH)
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    }

    /// Create a new multi-index file for writing to `out` from `sources`, with the `RIDX` and `BTMP`
    /// chunks when `reverse_index` is set and there is an object to put in them.
    pub fn write_from_sources(
        sources: Sources<'_>,
        out: &mut dyn std::io::Write,
        progress: &mut dyn DynNestedProgress,
        should_interrupt: &AtomicBool,
        object_hash: gix_hash::Kind,
        reverse_index: bool,
    ) -> Result<Outcome, Error> {
        let Sources {
            existing,
            dropped,
            index_paths,
            preferred_index_name,
        } = sources;
        let out = gix_hash::io::Write::new(out, object_hash);
        // `ctx.info`: the packs of the existing multi-index first, in its order.
        let mut names: Vec<PathBuf> = existing.map_or_else(Vec::new, |(file, _)| file.index_names().to_vec());
        let start_pack = names.len();
        names.extend(
            index_paths
                .iter()
                .map(|p| PathBuf::from(p.file_name().expect("file name present"))),
        );
        // `pack_perm`: where each pack is once they are sorted by name and the dropped ones are gone.
        let mut by_name: Vec<usize> = (0..names.len()).filter(|&id| !dropped.contains(&names[id])).collect();
        by_name.sort_by(|a, b| names[*a].cmp(&names[*b]));
        let mut pack_perm = vec![u32::MAX; names.len()];
        for (to, from) in by_name.iter().enumerate() {
            pack_perm[*from] = to as u32;
        }
        let index_filenames_sorted: Vec<PathBuf> = by_name.iter().map(|id| names[*id].clone()).collect();
        let preferred_id = preferred_index_name
            .as_ref()
            .and_then(|name| names.iter().position(|candidate| candidate.as_os_str() == name.as_os_str()));

        let entries = {
            let mut entries = Vec::new();
            let start = Instant::now();
            let mut progress = progress.add_child_with_id(
                "Collecting entries".into(),
                ProgressId::FromPathsCollectingEntries.into(),
            );
            progress.init(Some(index_paths.len()), gix_features::progress::count("indices"));

            let mut add_pack = |pack_id: usize, path: &std::path::Path| -> Result<(), Error> {
                let index = crate::index::File::at(path, object_hash)?;
                let pack_mtime = pack_mtime(path);
                entries.reserve(index.num_objects() as usize);
                entries.extend(index.iter().map(|e| Entry {
                    id: e.oid,
                    pack_index: pack_id as u32,
                    pack_offset: e.pack_offset,
                    pack_mtime,
                    preferred: Some(pack_id) == preferred_id,
                }));
                Ok(())
            };
            // This could be parallelized… but it's probably not worth it unless you have 500mio objects.
            for (at, path) in index_paths.iter().enumerate() {
                add_pack(start_pack + at, path)?;
                progress.inc();
                if should_interrupt.load(Ordering::Relaxed) {
                    return Err(Error::Interrupted);
                }
            }
            if let Some((file, dir)) = existing {
                // `midx_fanout_add_midx_fanout_1()` skips what the preferred pack holds, as that pack's own
                // index is read instead (midx-write.c:276-305, :360-364).
                let preferred_id = preferred_id.filter(|id| *id < start_pack);
                if let Some(id) = preferred_id {
                    add_pack(id, &dir.join(&names[id]))?;
                }
                entries.extend((0..file.num_objects()).filter_map(|at| {
                    let (pack_index, pack_offset) = file.pack_id_and_pack_offset_at_index(at);
                    (Some(pack_index as usize) != preferred_id).then(|| Entry {
                        id: file.oid_at_index(at).to_owned(),
                        pack_index,
                        pack_offset,
                        pack_mtime: 0,
                        preferred: false,
                    })
                }));
            }
            progress.show_throughput(start);

            let start = Instant::now();
            progress.set_name("Deduplicate".into());
            progress.init(Some(entries.len()), gix_features::progress::count("entries"));
            // `midx_oid_compare()` (midx-write.c:203-224): of several copies of
            // one object, the preferred pack's comes first ("Sort objects in a
            // preferred pack first when multiple copies exist"), then the newest
            // pack's, then the lowest pack id's — and dedup keeps the first.
            entries.sort_by(|l, r| {
                l.id.cmp(&r.id)
                    .then_with(|| r.preferred.cmp(&l.preferred))
                    .then_with(|| r.pack_mtime.cmp(&l.pack_mtime))
                    .then_with(|| l.pack_index.cmp(&r.pack_index))
            });
            entries.dedup_by_key(|e| e.id);
            for entry in &mut entries {
                // An id past the packs a damaged file names has no place to go to.
                entry.pack_index = pack_perm.get(entry.pack_index as usize).copied().unwrap_or(u32::MAX);
            }
            progress.inc_by(entries.len());
            progress.show_throughput(start);
            if should_interrupt.load(Ordering::Relaxed) {
                return Err(Error::Interrupted);
            }
            entries
        };
        let reverse_index = reverse_index && !entries.is_empty();

        let mut cf = gix_chunk::file::Index::for_writing();
        cf.plan_chunk(
            multi_index::chunk::index_names::ID,
            multi_index::chunk::index_names::storage_size(&index_filenames_sorted),
        );
        cf.plan_chunk(multi_index::chunk::fanout::ID, multi_index::chunk::fanout::SIZE as u64);
        cf.plan_chunk(
            multi_index::chunk::lookup::ID,
            multi_index::chunk::lookup::storage_size(entries.len(), object_hash),
        );
        cf.plan_chunk(
            multi_index::chunk::offsets::ID,
            multi_index::chunk::offsets::storage_size(entries.len()),
        );

        let num_large_offsets = multi_index::chunk::large_offsets::num_large_offsets(&entries);
        if let Some(num_large_offsets) = num_large_offsets {
            cf.plan_chunk(
                multi_index::chunk::large_offsets::ID,
                multi_index::chunk::large_offsets::storage_size(num_large_offsets),
            );
        }

        // git plans `RIDX` and `BTMP` last, after the optional `LOFF`, and both
        // together (midx-write.c:1674-1682, v2.55.0).
        let (order, bitmapped_packs) = if reverse_index {
            let placement: Vec<(u32, crate::data::Offset)> =
                entries.iter().map(|e| (e.pack_index, e.pack_offset)).collect();
            let preferred = preferred_id.map(|id| pack_perm[id]);
            super::pack_order(&placement, preferred, index_filenames_sorted.len())
        } else {
            (Vec::new(), Vec::new())
        };
        if reverse_index {
            cf.plan_chunk(
                multi_index::chunk::revindex::ID,
                multi_index::chunk::revindex::storage_size(entries.len()),
            );
            cf.plan_chunk(
                multi_index::chunk::bitmapped_packs::ID,
                multi_index::chunk::bitmapped_packs::storage_size(index_filenames_sorted.len()),
            );
        }

        let mut write_progress =
            progress.add_child_with_id("Writing multi-index".into(), ProgressId::BytesWritten.into());
        let write_start = Instant::now();
        write_progress.init(
            Some(cf.planned_storage_size() as usize + multi_index::File::<MMap>::HEADER_LEN),
            gix_features::progress::bytes(),
        );
        let mut out = gix_features::progress::Write {
            inner: out,
            progress: write_progress,
        };

        let bytes_written = multi_index::File::<MMap>::write_header(
            &mut out,
            cf.num_chunks().try_into().expect("BUG: wrote more than 256 chunks"),
            index_filenames_sorted.len() as u32,
            object_hash,
        )
        .map_err(gix_hash::io::Error::from)?;

        {
            progress.set_name("Writing chunks".into());
            progress.init(Some(cf.num_chunks()), gix_features::progress::count("chunks"));

            let mut chunk_write = cf
                .into_write(&mut out, bytes_written)
                .map_err(gix_hash::io::Error::from)?;
            while let Some(chunk_to_write) = chunk_write.next_chunk() {
                match chunk_to_write {
                    multi_index::chunk::index_names::ID => {
                        multi_index::chunk::index_names::write(&index_filenames_sorted, &mut chunk_write)
                    }
                    multi_index::chunk::fanout::ID => multi_index::chunk::fanout::write(&entries, &mut chunk_write),
                    multi_index::chunk::lookup::ID => multi_index::chunk::lookup::write(&entries, &mut chunk_write),
                    multi_index::chunk::offsets::ID => {
                        multi_index::chunk::offsets::write(&entries, num_large_offsets.is_some(), &mut chunk_write)
                    }
                    multi_index::chunk::large_offsets::ID => multi_index::chunk::large_offsets::write(
                        &entries,
                        num_large_offsets.expect("available if planned"),
                        &mut chunk_write,
                    ),
                    multi_index::chunk::revindex::ID => {
                        multi_index::chunk::revindex::write(&order, &mut chunk_write)
                    }
                    multi_index::chunk::bitmapped_packs::ID => {
                        multi_index::chunk::bitmapped_packs::write(&bitmapped_packs, &mut chunk_write)
                    }
                    unknown => unreachable!("BUG: forgot to implement chunk {:?}", std::str::from_utf8(&unknown)),
                }
                .map_err(gix_hash::io::Error::from)?;
                progress.inc();
                if should_interrupt.load(Ordering::Relaxed) {
                    return Err(Error::Interrupted);
                }
            }
        }

        // write trailing checksum
        let multi_index_checksum = out.inner.hash.try_finalize().map_err(gix_hash::io::Error::from)?;
        out.inner
            .inner
            .write_all(multi_index_checksum.as_slice())
            .map_err(gix_hash::io::Error::from)?;
        out.progress.show_throughput(write_start);

        Ok(Outcome {
            multi_index_checksum,
            entries: entries
                .into_iter()
                .map(|entry| super::EntryInfo {
                    id: entry.id,
                    pack_index: entry.pack_index,
                    pack_offset: entry.pack_offset,
                })
                .collect(),
            pack_order: order,
        })
    }
}

impl multi_index::File<crate::MMap> {
    fn write_header(
        out: &mut dyn std::io::Write,
        num_chunks: u8,
        num_indices: u32,
        object_hash: gix_hash::Kind,
    ) -> std::io::Result<usize> {
        out.write_all(Self::SIGNATURE)?;
        out.write_all(&[crate::multi_index::Version::V1 as u8])?;
        out.write_all(&[object_hash as u8])?;
        out.write_all(&[num_chunks])?;
        out.write_all(&[0])?; /* unused number of base files */
        out.write_all(&num_indices.to_be_bytes())?;

        Ok(Self::HEADER_LEN)
    }
}

