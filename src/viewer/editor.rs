//! A small text editor sharing the viewer's background syntax highlighter.
//! Only complete, losslessly decoded files can be edited. The original bytes
//! also let Save notice changes made by another program before overwriting.
//! Source files get the language server's help, if one is installed (see
//! `lsp`). On screen: `crate::ui::viewer::editor`.

use std::{
    fs::{self, File},
    io::Read,
    path::Path,
    sync::Arc,
};

use egui::{Context, text::CCursorRange};

use super::{Kind, MAX_BYTES, comment, lsp, syntax};

#[derive(Clone, Copy)]
enum Encoding {
    Utf8 { bom: bool },
    Utf16 { little_endian: bool },
}

impl Encoding {
    fn decode(bytes: &[u8]) -> Result<(Self, String), String> {
        let invalid =
            || "This file contains invalid text; open it externally to edit it.".to_string();
        let (encoding, text) = match bytes {
            [0xFF, 0xFE, rest @ ..] | [0xFE, 0xFF, rest @ ..] => {
                let little_endian = bytes[0] == 0xFF;
                let (pairs, remainder) = rest.as_chunks::<2>();
                if !remainder.is_empty() {
                    return Err(invalid());
                }
                let units: Vec<u16> = pairs
                    .iter()
                    .map(|&pair| {
                        if little_endian {
                            u16::from_le_bytes(pair)
                        } else {
                            u16::from_be_bytes(pair)
                        }
                    })
                    .collect();
                (
                    Self::Utf16 { little_endian },
                    String::from_utf16(&units).map_err(|_| invalid())?,
                )
            }
            _ => {
                let (bom, bytes) = match bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
                    Some(rest) => (true, rest),
                    None => (false, bytes),
                };
                (
                    Self::Utf8 { bom },
                    std::str::from_utf8(bytes)
                        .map_err(|_| invalid())?
                        .to_owned(),
                )
            }
        };
        if text.contains('\0') {
            return Err("This file contains binary data; open it externally to edit it.".into());
        }
        Ok((encoding, text))
    }

    fn encode(self, text: &str) -> Vec<u8> {
        match self {
            Self::Utf8 { bom } => {
                let mut bytes = Vec::with_capacity(text.len() + 3);
                if bom {
                    bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
                }
                bytes.extend_from_slice(text.as_bytes());
                bytes
            }
            Self::Utf16 { little_endian } => {
                let mut bytes = if little_endian {
                    vec![0xFF, 0xFE]
                } else {
                    vec![0xFE, 0xFF]
                };
                for unit in text.encode_utf16() {
                    bytes.extend_from_slice(&if little_endian {
                        unit.to_le_bytes()
                    } else {
                        unit.to_be_bytes()
                    });
                }
                bytes
            }
        }
    }
}

pub(crate) struct Editor {
    pub(crate) text: String,
    original: String,
    /// Updated only when the text changes, for highlighting and find caches.
    pub(crate) snapshot: Arc<str>,
    disk: Vec<u8>,
    encoding: Encoding,
    crlf: bool,
    dirty: bool,
    /// Save found the file changed by another program, and took in what's
    /// there now: the next Save overwrites it, unless it changes again.
    conflict: bool,
    pub(crate) lines: usize,
    pub(crate) layout: syntax::Source,
    pub(crate) focus: bool,
    /// The file, open in its language's server.
    pub(crate) lsp: Option<lsp::DocLsp>,
}

impl Editor {
    pub(crate) fn load(path: &Path) -> Result<Self, String> {
        let disk = read_complete(path)?;
        let (encoding, text) = Encoding::decode(&disk)?;
        let crlf = text.contains("\r\n");
        // egui edits LF newlines. Save restores Windows line endings.
        let text = text.replace("\r\n", "\n");
        Ok(Self {
            lines: text.bytes().filter(|&b| b == b'\n').count() + 1,
            snapshot: Arc::from(text.as_str()),
            original: text.clone(),
            text,
            disk,
            encoding,
            crlf,
            dirty: false,
            conflict: false,
            layout: syntax::Source::default(),
            focus: true,
            lsp: None,
        })
    }

    /// Open the file, of `kind`, at `path`, in its language's server, if
    /// there is one; or again in a new one, after Settings or Restart
    /// replaced it. Call every pass while editing.
    pub(crate) fn link_lsp(
        &mut self,
        ctx: &Context,
        servers: &mut lsp::Servers,
        path: &Path,
        kind: Kind,
    ) {
        if self.lsp.as_ref().is_some_and(|lsp| lsp.stale(servers)) {
            self.lsp = None;
        }
        if self.lsp.is_none()
            && let Kind::Code(language) = kind
        {
            self.lsp = servers.attach(ctx, path, language, &self.snapshot);
        }
    }

    pub(crate) fn lsp_mut(&mut self) -> Option<&mut lsp::DocLsp> {
        self.lsp.as_mut()
    }

    /// Where go to definition went, in another file.
    pub(crate) fn take_jump(&mut self) -> Option<lsp::Jump> {
        self.lsp.as_mut()?.take_jump()
    }

    pub(crate) fn dirty(&self) -> bool {
        self.dirty
    }

    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    /// Whether the next Save overwrites another program's change; see [Self::save].
    pub(crate) fn conflict(&self) -> bool {
        self.conflict
    }

    /// Write the draft, unless the file changed on disk since it was read or
    /// last saved: then warn instead, and overwrite on the next Save.
    pub(crate) fn save(&mut self, path: &Path) -> Result<(), String> {
        if !self.dirty {
            return Ok(());
        }
        // Comparing contents also catches a replacement with the same mtime.
        // A deleted file reads as empty, so Save can recreate it.
        let deleted = path.try_exists().is_ok_and(|exists| !exists);
        let read = |limit| {
            if deleted {
                Ok(Vec::new())
            } else {
                read_bytes(path, limit)
            }
        };
        if read(self.disk.len() as u64 + 1)? != self.disk {
            // All of it, for the next Save to compare.
            self.disk = read(u64::MAX)?;
            self.conflict = true;
            return Err("The file changed on disk. Your edits are kept: Overwrite (Ctrl+S) to replace it with them, or Reload to discard them.".into());
        }
        let text = if self.crlf {
            self.text.replace('\n', "\r\n")
        } else {
            self.text.clone()
        };
        let bytes = self.encoding.encode(&text);
        fs::write(path, &bytes).map_err(|e| format!("Couldn't save {}: {e}", path.display()))?;
        self.disk = bytes;
        self.original.clone_from(&self.text);
        self.dirty = false;
        self.conflict = false;
        if let Some(lsp) = &mut self.lsp {
            lsp.saved();
        }
        Ok(())
    }

    /// Record a change to the text, made by the box or before it's drawn.
    pub(crate) fn changed(&mut self, ctx: &Context) {
        self.dirty = self.text != self.original;
        self.lines = self.text.bytes().filter(|&b| b == b'\n').count() + 1;
        // Update the toolbar and title, drawn before the editor.
        ctx.request_repaint();
    }
}

/// Ctrl+Y, as in JetBrains IDEs: delete the lines `range` touches, with their
/// newline, returning where the caret goes: its column, on the line now in
/// their place. A selection ending at the start of a line leaves that line.
pub(crate) fn delete_lines(text: &mut String, range: CCursorRange) -> usize {
    let mut chars: Vec<char> = text.chars().collect();
    let line_start = |chars: &[char], i: usize| {
        chars[..i]
            .iter()
            .rposition(|&c| c == '\n')
            .map_or(0, |n| n + 1)
    };
    let [start, end] = range.sorted_cursors().map(|c| c.index.0.min(chars.len()));
    let caret = range.primary.index.0.min(chars.len());
    let column = caret - line_start(&chars, caret);

    let mut from = line_start(&chars, start);
    let last = if end > start && end == line_start(&chars, end) {
        end - 1
    } else {
        end
    };
    let to = chars[last..]
        .iter()
        .position(|&c| c == '\n')
        .map_or(chars.len(), |n| last + n + 1);
    // The last line has no newline of its own: take the one before it.
    if from > 0 && to == chars.len() && chars[from..to].last() != Some(&'\n') {
        from -= 1;
    }
    chars.drain(from..to);

    let start = line_start(&chars, from);
    let len = chars[start..]
        .iter()
        .position(|&c| c == '\n')
        .unwrap_or(chars.len() - start);
    *text = chars.into_iter().collect();
    start + column.min(len)
}

/// Tab over a selection, as in JetBrains IDEs: put `unit` before each line
/// `range` touches, except empty ones, unless all are. Returns the selection
/// over the same text, taking in the indent at its start.
pub(crate) fn indent(text: &mut String, range: CCursorRange, unit: &'static str) -> CCursorRange {
    let lines = comment::lines(text, range);
    let mut edits: Vec<comment::Edit> = lines
        .iter()
        .filter(|(_, line)| !line.is_empty())
        .map(|&(at, _)| (at, 0, unit))
        .collect();
    if edits.is_empty() {
        edits = lines.iter().map(|&(at, _)| (at, 0, unit)).collect();
    }

    comment::apply(text, range, &edits)
}

/// Shift+Tab, as in JetBrains IDEs: take one level, `width` columns, of
/// indentation off each line `range` touches, or all of it if it's less. A
/// tab reaches the next multiple of `width`, so mixed tabs and spaces come
/// off by what they look like. Returns the selection over the same text; an
/// end in the indentation taken off goes to its line's start.
pub(crate) fn unindent(text: &mut String, range: CCursorRange, width: usize) -> CCursorRange {
    let edits: Vec<comment::Edit> = comment::lines(text, range)
        .into_iter()
        .filter_map(|(at, line)| {
            let mut column = 0;
            let len = line
                .bytes()
                .take_while(|&b| {
                    let take = column < width && matches!(b, b' ' | b'\t');
                    column = if b == b'\t' { width } else { column + 1 };
                    take
                })
                .count();
            (len > 0).then_some((at, len, ""))
        })
        .collect();

    comment::apply(text, range, &edits)
}

fn read_complete(path: &Path) -> Result<Vec<u8>, String> {
    let bytes = read_bytes(path, MAX_BYTES + 1)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(
            "Files larger than 1 MB can be viewed here; open externally to edit the whole file."
                .into(),
        );
    }
    Ok(bytes)
}

fn read_bytes(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    let read = || -> std::io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        File::open(path)?.take(limit).read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    read().map_err(|e| format!("Couldn't read {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use egui::text::CCursor;

    use super::*;

    /// `unindent` over chars `from..to` of `text`: the text, and the
    /// selection after, as chars.
    fn unindent_at(text: &str, from: usize, to: usize) -> (String, (usize, usize)) {
        let mut text = text.to_owned();
        let range = CCursorRange::two(CCursor::new(from), CCursor::new(to));
        let range = unindent(&mut text, range, 4);
        (text, (range.secondary.index.0, range.primary.index.0))
    }

    #[test]
    fn unindent_caret_line() {
        // One level, keeping the caret on the same text.
        assert_eq!(
            unindent_at("a\n        b", 11, 11),
            ("a\n    b".into(), (7, 7))
        );
        assert_eq!(unindent_at("\t\tb", 3, 3), ("\tb".into(), (2, 2)));
        // Less than a level: all of it.
        assert_eq!(unindent_at("  b", 3, 3), ("b".into(), (1, 1)));
        // Mixed, by its width: 2 spaces and a tab are a level.
        assert_eq!(unindent_at("  \t\tb", 5, 5), ("\tb".into(), (2, 2)));
        // A caret in the indentation taken off goes to the line's start.
        assert_eq!(unindent_at("x\n      b", 4, 4), ("x\n  b".into(), (2, 2)));
        // Nothing to take off.
        assert_eq!(unindent_at("b", 1, 1), ("b".into(), (1, 1)));
    }

    #[test]
    fn unindent_selection() {
        let text = "    a\n  b\nc\n\t\td\ne";
        // From after `a` to the start of `e`, which stays as it is.
        let end = text.find('e').unwrap();
        assert_eq!(
            unindent_at(text, 5, end),
            ("a\nb\nc\n\td\ne".into(), (1, 9))
        );
        // A selection from a line's start keeps its start there.
        assert_eq!(
            unindent_at(text, 0, 9),
            ("a\nb\nc\n\t\td\ne".into(), (0, 3))
        );
    }
}
