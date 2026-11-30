use bstr::ByteSlice;

/// An iterator over line-wise ignore patterns parsed from a buffer.
pub struct Lines<'a> {
    lines: bstr::Lines<'a>,
    line_no: usize,
    /// Only if `true` we will be able to parse precious files.
    support_precious: bool,
}

impl<'a> Lines<'a> {
    /// Create a new instance from `buf` to parse ignore patterns from.
    ///
    /// If `support_precious` is `true`, we will parse `$` prefixed entries as precious.
    /// This is backward-incompatible as files that actually start with `$` like `$houdini`
    /// will then not be ignored anymore, instead it ignores `houdini`.
    pub fn new(buf: &'a [u8], support_precious: bool) -> Self {
        let bom = unicode_bom::Bom::from(buf);
        Lines {
            lines: buf[bom.len()..].lines(),
            line_no: 0,
            support_precious,
        }
    }
}

impl Iterator for Lines<'_> {
    type Item = (gix_glob::Pattern, usize, crate::Kind);

    fn next(&mut self) -> Option<Self::Item> {
        for mut line in self.lines.by_ref() {
            self.line_no += 1;
            let first = match line.first().copied() {
                Some(b'#') | None => continue,
                Some(c) => c,
            };
            let (kind, can_negate) = if self.support_precious && first == b'$' {
                line = &line[1..];
                (crate::Kind::Precious, false)
            } else {
                let second = line.get(1);
                if first == b'!' && second == Some(&b'$') {
                    gix_trace::error!(
                        "Line {} starts with !$ which is not allowed ('{}')",
                        self.line_no,
                        line.as_bstr()
                    );
                    continue;
                }
                if first == b'\\' && second == Some(&b'$') {
                    line = &line[1..];
                }
                (crate::Kind::Expendable, true)
            };

            line = truncate_non_escaped_trailing_spaces(line);
            // `add_patterns_from_buffer()` hands every non-empty, non-comment line to
            // `add_pattern()` once `trim_trailing_spaces()` ran (dir.c:1246-1252), and
            // `parse_path_pattern()` refuses nothing (dir.c:702-738): a line of spaces is
            // the empty pattern and `!` alone its negation, which `gix_glob` drops, and a
            // lone `/` loses its trailing slash first, so it is the empty pattern under
            // `PATTERN_FLAG_MUSTBEDIR` where `gix_glob` reads an absolute one. They are
            // built here as `parse_path_pattern()` flags them: no `/` left, so
            // `PATTERN_FLAG_NODIR`, and no wildcard. `match_basename()` then matches them
            // against the empty basename of a `<dir>/` path (dir.c:1333-1340).
            let (rest, negative) = match line.strip_prefix(b"!") {
                Some(rest) if can_negate => (rest, gix_glob::pattern::Mode::NEGATIVE),
                _ => (line, gix_glob::pattern::Mode::empty()),
            };
            let empty = match rest {
                b"" => Some(negative),
                b"/" => Some(negative | gix_glob::pattern::Mode::MUST_BE_DIR),
                _ => None,
            };
            let res = match empty {
                Some(mode) => Some(gix_glob::Pattern {
                    text: Default::default(),
                    mode: mode | gix_glob::pattern::Mode::NO_SUB_DIR,
                    first_wildcard_pos: None,
                }),
                None if can_negate => gix_glob::Pattern::from_bytes(line),
                None => gix_glob::Pattern::from_bytes_without_negation(line),
            };
            match res {
                None => continue,
                Some(pattern) => return Some((pattern, self.line_no, kind)),
            }
        }
        None
    }
}

/// We always copy just because that's ultimately needed anyway, not because we always have to.
fn truncate_non_escaped_trailing_spaces(buf: &[u8]) -> &[u8] {
    let mut last_space_pos = None;
    let mut bytes = buf.iter().enumerate();
    while let Some((pos, b)) = bytes.next() {
        match *b {
            b' ' => {
                last_space_pos.get_or_insert(pos);
                continue;
            }
            b'\\' if bytes.next().is_none() => {
                return buf;
            }
            _ => {}
        }
        last_space_pos = None;
    }

    if let Some(pos) = last_space_pos {
        &buf[..pos]
    } else {
        buf
    }
}
