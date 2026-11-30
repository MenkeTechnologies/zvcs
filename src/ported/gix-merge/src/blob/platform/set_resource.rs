use bstr::{BStr, BString};

use crate::blob::{Platform, ResourceKind, pipeline, platform::Resource};

/// The error returned by [Platform::set_resource](Platform::set_resource).
#[derive(Debug, thiserror::Error)]
#[expect(missing_docs)]
pub enum Error {
    #[error("Can only diff blobs, not {mode:?}")]
    InvalidMode { mode: gix_object::tree::EntryKind },
    #[error("Failed to read {kind:?} worktree data from '{rela_path}'")]
    Io {
        rela_path: BString,
        kind: ResourceKind,
        source: std::io::Error,
    },
    #[error("Failed to obtain attributes for {kind:?} resource at '{rela_path}'")]
    Attributes {
        rela_path: BString,
        kind: ResourceKind,
        source: std::io::Error,
    },
    #[error(transparent)]
    ConvertToMergeable(#[from] pipeline::convert_to_mergeable::Error),
}

/// Preparation
impl Platform {
    /// Store enough information about a resource to eventually use it in a merge, where…
    ///
    /// * `id` is the hash of the resource. If it [is null](gix_hash::ObjectId::is_null()), it should either
    ///   be a resource in the worktree, or it's considered a non-existing, deleted object.
    ///   If an `id` is known, as the hash of the object as (would) be stored in `git`, then it should be provided
    ///   for completeness. Note that it's not expected to be in `objects` if `rela_path` is set and a worktree-root
    ///   is available for `kind`.
    /// * `mode` is the kind of object (only blobs and executables are allowed)
    /// * `rela_path` is the relative path as seen from the (work)tree root.
    /// * `kind` identifies the side of the merge this resource will be used for.
    /// * `objects` provides access to the object database in case the resource can't be read from a worktree.
    pub fn set_resource(
        &mut self,
        id: gix_hash::ObjectId,
        mode: gix_object::tree::EntryKind,
        rela_path: &BStr,
        kind: ResourceKind,
        objects: &impl gix_object::FindObjectOrHeader,
    ) -> Result<(), Error> {
        if !matches!(
            mode,
            gix_object::tree::EntryKind::Blob | gix_object::tree::EntryKind::BlobExecutable
        ) {
            return Err(Error::InvalidMode { mode });
        }
        // `merge_3way()` initializes the attribute index and `ll_merge()` renormalizes all three
        // versions (merge-ort.c:2121-2122, merge-ll.c:423-427).
        self.attr_index_initialized();
        self.attr_stack_bootstrapped();
        let entry = self
            .attr_stack
            .at_entry(rela_path, None, objects)
            .map_err(|err| Error::Attributes {
                source: err,
                kind,
                rela_path: rela_path.to_owned(),
            })?;

        let storage = match kind {
            ResourceKind::OtherOrTheirs => &mut self.other,
            ResourceKind::CommonAncestorOrBase => &mut self.ancestor,
            ResourceKind::CurrentOrOurs => &mut self.current,
        };

        let mut buf_storage = Vec::new();
        let out = self.filter.convert_to_mergeable(
            &id,
            mode,
            rela_path,
            kind,
            &mut |_, out| {
                let _ = entry.matching_attributes(out);
            },
            objects,
            self.filter_mode,
            storage.as_mut().map_or(&mut buf_storage, |s| &mut s.buffer),
        )?;

        match storage {
            None => {
                *storage = Some(Resource {
                    id,
                    rela_path: rela_path.to_owned(),
                    data: out,
                    mode,
                    buffer: buf_storage,
                });
            }
            Some(storage) => {
                storage.id = id;
                storage.rela_path = rela_path.to_owned();
                storage.data = out;
                storage.mode = mode;
            }
        }
        Ok(())
    }
}

/// Renormalization
impl Platform {
    /// `initialize_attr_index()` (merge-ort.c:2049-2108): every entry it adds is followed by a
    /// `get_stream_filter()`, whose `convert_attrs()` builds attr.c's stack, so a merge with a
    /// `.gitattributes` in any of its trees bootstraps the root frame from the fake index here.
    fn attr_index_initialized(&mut self) {
        if self.filter_mode != pipeline::Mode::Renormalize {
            return;
        }
        if let Some(root) = self.attr_index_root {
            self.renormalize_attr_root.get_or_insert(root);
        }
    }

    /// `renormalize_buffer()` starts with `convert_attrs()` (convert.c:1548), which bootstraps
    /// attr.c's stack from the fake index when nothing did before.
    fn attr_stack_bootstrapped(&mut self) {
        if self.filter_mode != pipeline::Mode::Renormalize {
            return;
        }
        let root = self.attr_index_root.flatten();
        self.renormalize_attr_root.get_or_insert(root);
    }

    /// `blob_unchanged()` (merge-ort.c:3748-3783): `true` if `side` holds what `base` holds once both
    /// went through `renormalize_buffer()` (convert.c:1542-1556), which is a conversion to the worktree
    /// form and back, with the attributes at `rela_path`.
    ///
    /// A mode change is a change (merge-ort.c:3761-3762), and so is a blob too large to be converted.
    pub fn blob_unchanged(
        &mut self,
        base: (gix_object::tree::EntryKind, &gix_hash::oid),
        side: (gix_object::tree::EntryKind, &gix_hash::oid),
        rela_path: &BStr,
        objects: &impl gix_object::FindObjectOrHeader,
    ) -> Result<bool, Error> {
        self.attr_index_initialized();
        if base.0 != side.0 {
            return Ok(false);
        }
        if base.1 == side.1 {
            return Ok(true);
        }
        self.attr_stack_bootstrapped();
        let entry = self
            .attr_stack
            .at_entry(rela_path, None, objects)
            .map_err(|err| Error::Attributes {
                source: err,
                kind: ResourceKind::CommonAncestorOrBase,
                rela_path: rela_path.to_owned(),
            })?;
        let mut bufs = [Vec::new(), Vec::new()];
        for ((mode, id), buf) in [base, side].into_iter().zip(bufs.iter_mut()) {
            let data = self.filter.convert_to_mergeable(
                id,
                mode,
                rela_path,
                ResourceKind::CommonAncestorOrBase,
                &mut |_, out| {
                    let _ = entry.matching_attributes(out);
                },
                objects,
                pipeline::Mode::Renormalize,
                buf,
            )?;
            if !matches!(data, Some(pipeline::Data::Buffer)) {
                return Ok(false);
            }
        }
        Ok(bufs[0] == bufs[1])
    }
}
