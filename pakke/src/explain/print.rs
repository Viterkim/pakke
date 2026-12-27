use super::{
    ColumnError, DecodeError, SecretRanges, Stop, Trace, reason, schema::Cover, show::Show,
};
use crate::{PakError, PakReason};
use std::{
    fmt::{Arguments, Write},
    ops::Range,
};

const MAX_OUTPUT: usize = 256 * 1024;

pub fn trimmed(path: &str) -> &str {
    path.trim_start_matches(['.', ':', ' '])
}

impl Trace<'_> {
    pub fn expect(&mut self, name: &str) {
        self.expected.clear();
        self.expected.push_str(name);
        self.start = self.reader.position();
    }

    pub fn line(&mut self, text: Arguments<'_>) -> Result<(), Stop> {
        let end = self.reader.position();
        if let Some(decode_error) = &self.decode_error
            && self.start >= decode_error.at
        {
            let truncated = matches!(decode_error.error.reason, PakReason::Truncated);
            if end > self.start && !truncated {
                return Err(Stop::DecodeFailed);
            }
            self.output_before_error.get_or_insert(self.output.len());
        }

        if !self.omitted && self.output.len() < MAX_OUTPUT {
            let margin: usize = if self.table { 27 } else { 9 };
            let hex = self.hex(self.start..end, self.table);
            let margin = margin.max(hex.chars().count() + 2);
            let indent = 2 * self.indent;
            let _ = writeln!(
                self.output,
                "{hex:margin$}{:indent$}{}{text}",
                "", self.label
            );
            if self.output.len() >= MAX_OUTPUT {
                self.output.push_str("… output truncated\n");
                self.shortened = true;
            }
        }

        self.label.clear();
        self.start = end;
        Ok(())
    }

    pub fn value_line(&mut self, ty: &str, value: &str, is_long: bool) -> Result<(), Stop> {
        if self.covers(is_long) {
            self.hide(self.start..self.reader.position());
            return self.line(format_args!("{ty} = hidden"));
        }
        self.line(format_args!("{ty} = {value}"))
    }

    pub fn covers(&self, is_long: bool) -> bool {
        match self.cover {
            Cover::Nothing => false,
            Cover::Long => is_long,
            Cover::All => true,
        }
    }

    // A bad variant tag can make secret bytes look like lengths.
    pub fn hides(&self, show: Show<'_>) -> bool {
        match show {
            Show::Number(_) | Show::Word(_) => self.covers(false),
            Show::Length => self.covers(true),
            Show::Tag(_) => false,
        }
    }

    pub fn covered(
        &mut self,
        cover: Cover,
        run: impl FnOnce(&mut Self) -> Result<(), Stop>,
    ) -> Result<(), Stop> {
        let outer = self.cover;
        self.cover = outer.max(cover);
        run(self)?;

        self.cover = outer;
        Ok(())
    }

    pub fn list_cover(&self) -> Cover {
        match self.cover {
            Cover::Nothing => Cover::Nothing,
            Cover::Long | Cover::All => Cover::All,
        }
    }

    fn hex(&mut self, range: Range<usize>, table: bool) -> String {
        let limit = if table { 8 } else { 32 };
        let length = range.len();
        let mut hex = String::new();
        for at in range.take(limit) {
            if !hex.is_empty() {
                hex.push(' ');
            }
            self.byte(&mut hex, at);
        }

        if length > limit {
            self.shortened = true;
            hex.push_str(" …");
            if !table {
                let _ = write!(hex, " ({length} bytes)");
            }
        }
        hex
    }

    fn byte(&self, hex: &mut String, at: usize) {
        let next = self.redacted.partition_point(|range| range.start <= at);
        if self.redacted[..next]
            .last()
            .is_some_and(|range| at < range.end)
        {
            hex.push_str("**");
            return;
        }

        let _ = write!(hex, "{:02x}", self.bytes[at]);
    }

    pub fn hide(&mut self, mut range: Range<usize>) {
        if range.is_empty() {
            return;
        }

        while let Some(last) = self.redacted.last()
            && range.start <= last.end
        {
            range = range.start.min(last.start)..range.end.max(last.end);
            self.redacted.pop();
        }
        self.redacted.push(range);
    }

    pub fn hide_decoded_secrets(&mut self, secrets: SecretRanges, place: Range<usize>) {
        let start = self.bytes.as_ptr() as usize;
        let end = start + self.bytes.len();

        for secret in secrets {
            // A handwritten decoder may have copied the secret to another buffer.
            if secret.start < start || secret.end > end {
                self.hide(place.clone());
            } else if !secret.is_empty() {
                self.hide(secret.start - start..secret.end - start);
            }
        }
    }

    pub fn hide_encoded_secrets(&mut self, place: Range<usize>) {
        for index in 0..self.encoded_secrets.len() {
            let secret = &self.encoded_secrets[index];
            self.hide(secret.start.max(place.start)..secret.end.min(place.end));
        }
    }

    pub fn finish(&mut self, result: Result<(), Stop>) {
        match (self.decode_error.take(), result) {
            (None, Ok(()) | Err(Stop::DecodeFailed)) => {}
            (None, Err(Stop::Error(error))) => self.print_trace_error(&error),
            (Some(decode), Err(Stop::Error(error)))
                if decode.at > self.start || decode.reason == reason(&error) =>
            {
                self.print_trace_error(&decode.error);
            }
            (Some(decode), _) => self.print_decode_error(&decode),
        }

        if self.snapshot && self.shortened {
            self.dump();
        }
    }

    fn visible_reason(&self, error: &PakError) -> String {
        match &error.reason {
            _ if self.cover == Cover::Nothing => reason(error),
            PakReason::TypeChanged { .. } | PakReason::ValueRefused { .. } => {
                "its error can have the secret in it".into()
            }
            PakReason::Invalid { msg, .. } => msg.to_string(),
            PakReason::MaxLen { max, unit, .. } => format!("too many {unit}, max {max}"),
            PakReason::NotSaved { .. } => "not a file from save".into(),
            PakReason::TooDeep { .. }
            | PakReason::TooMuchMemory { .. }
            | PakReason::Allocation { .. }
            | PakReason::UnsaidSecret { .. }
            | PakReason::Truncated
            | PakReason::Empty
            | PakReason::Broken
            | PakReason::CutOff { .. }
            | PakReason::OtherType { .. }
            | PakReason::NoFile { .. }
            | PakReason::File { .. }
            | PakReason::NotFlushed { .. }
            | PakReason::OldCache { .. }
            | PakReason::OtherFormat { .. } => reason(error),
        }
    }

    fn print_trace_error(&mut self, error: &PakError) {
        let reason = self.visible_reason(error);
        let rest = self.rest(self.start);
        let path = trimmed(&self.path);
        let colon = if path.is_empty() { "" } else { ": " };
        let _ = writeln!(
            self.output,
            "offset {}: expected {path}{colon}{} ({reason}), rest: {rest}",
            self.start, self.expected
        );
    }

    pub fn defer_column_error(&mut self, error: PakError) -> Result<(), Stop> {
        let Some(decode_error) = &self.decode_error else {
            return Err(error.into());
        };

        if self.column_error.is_none() && decode_error.reason == reason(&error) {
            self.column_error = Some(ColumnError {
                error,
                path: self.path.clone(),
                expected: self.expected.clone(),
                start: self.start,
                output: self.output.len(),
            });
        }
        Ok(())
    }

    pub fn finish_columns(&mut self) -> Result<(), Stop> {
        let Some(column_error) = self.column_error.take() else {
            return Ok(());
        };

        self.output.truncate(column_error.output);
        self.path = column_error.path;
        self.expected = column_error.expected;
        self.start = column_error.start;
        Err(column_error.error.into())
    }

    fn print_decode_error(&mut self, decode: &DecodeError) {
        if let Some(end) = self.output_before_error {
            self.output.truncate(end);
        }

        let field = match decode.error.field() {
            Some(field) => format!("{field} "),
            None => String::new(),
        };
        let reason = self.visible_reason(&decode.error);
        let rest = self.rest(decode.at);
        let _ = writeln!(
            self.output,
            "offset {}: refused {field}({reason}), rest: {rest}",
            decode.at
        );
    }

    fn rest(&mut self, at: usize) -> String {
        if at == self.bytes.len() {
            return "empty".into();
        }
        if self.may_have_secret {
            self.hide(at..self.bytes.len());
            return "hidden".into();
        }

        self.hex(at..self.bytes.len(), false)
    }

    fn dump(&mut self) {
        let mut text = String::from("\nAll bytes\n");
        for at in 0..self.bytes.len() {
            if at.is_multiple_of(16) {
                let _ = write!(text, "{at:08x}");
            }

            text.push(' ');
            self.byte(&mut text, at);
            if at % 16 == 15 || at + 1 == self.bytes.len() {
                text.push('\n');
            }
        }

        self.output.push_str(&text);
    }

    pub fn inside(
        &mut self,
        name: Arguments<'_>,
        run: impl FnOnce(&mut Self) -> Result<(), Stop>,
    ) -> Result<(), Stop> {
        let end = self.path.len();
        let _ = self.path.write_fmt(name);
        run(self)?;

        self.path.truncate(end);
        Ok(())
    }

    pub fn several(
        &mut self,
        count: usize,
        what: &str,
        mut each: impl FnMut(&mut Self, usize) -> Result<(), Stop>,
    ) -> Result<(), Stop> {
        let omitted = self.omitted;
        let mut index = 0;
        while index < count {
            if count > 11 && index == 8 {
                self.shortened = true;
                self.expect(what);
                self.line(format_args!("… {} {what} omitted", count - 10))?;
                self.omitted = true;
            }
            if count - index == 2 {
                self.omitted = omitted;
            }

            let start = self.reader.position();
            each(self, index)?;
            index += 1;

            // An empty struct uses no bytes, so we can jump straight to the last two rows.
            if index > 8 && self.reader.position() == start {
                index = index.max(count - 2);
            }
        }
        Ok(())
    }
}
