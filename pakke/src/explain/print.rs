use super::{Refusal, Stop, Suspect, Trace, reason, schema::Cover, show::Show};
use crate::{PakError, PakReason};
use std::{
    fmt::{Arguments, Write},
    ops::Range,
};

const MOST_OUTPUT: usize = 256 * 1024;

pub fn trimmed(path: &str) -> &str {
    path.trim_start_matches(['.', ':', ' '])
}

impl Trace<'_> {
    /// The next thing starts here, and this is what it should be.
    pub fn expect(&mut self, name: &str) {
        self.expected.clear();
        self.expected.push_str(name);
        self.start = self.reader.position();
    }

    pub fn line(&mut self, text: Arguments<'_>) -> Result<(), Stop> {
        let end = self.reader.position();
        if let Some(refusal) = &self.refusal
            && self.start >= refusal.at
        {
            // Decode takes a list of byte arrays in one go. When it's cut short we get to the end ourselves.
            let truncated = matches!(refusal.error.reason, PakReason::Truncated);
            if end > self.start && !truncated {
                return Err(Stop::Passed);
            }
            self.passed.get_or_insert(self.output.len());
        }

        if !self.hidden && self.output.len() < MOST_OUTPUT {
            let (most, margin) = if self.table { (8, 27) } else { (32, 9) };
            let mut hex = self.hex(self.start..end, most);
            if self.table && end - self.start > most {
                hex.push_str(" …");
            } else if end - self.start > most {
                let _ = write!(hex, " … ({} bytes)", end - self.start);
            }

            let margin = margin.max(hex.chars().count() + 2);
            let indent = 2 * self.indent;
            let _ = writeln!(
                self.output,
                "{hex:margin$}{:indent$}{}{text}",
                "", self.label
            );
            if self.output.len() >= MOST_OUTPUT {
                self.output.push_str("… output truncated\n");
                self.shortened = true;
            }
        }

        self.label.clear();
        self.start = end;
        Ok(())
    }

    /// A value, when nothing in it can be from a secret.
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

    /// With a wrong tag the lengths in a table are letters too.
    pub fn hides(&self, show: Show<'_>) -> bool {
        match show {
            Show::Number(_) | Show::Word(_) => self.covers(false),
            Show::Length => self.covers(true),
            Show::Tag(_) => false,
        }
    }

    /// Everything in here gets hidden like that, or like it was already.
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

    /// For what's in a list, there can be any number of those.
    pub fn list_cover(&self) -> Cover {
        match self.cover {
            Cover::Nothing => Cover::Nothing,
            Cover::Long | Cover::All => Cover::All,
        }
    }

    fn hex(&mut self, range: Range<usize>, most: usize) -> String {
        let mut hex = String::new();
        for at in range.clone().take(most) {
            if !hex.is_empty() {
                hex.push(' ');
            }
            self.byte(&mut hex, at);
        }

        self.shortened |= range.len() > most;
        hex
    }

    fn byte(&self, hex: &mut String, at: usize) {
        let next = self.stars.partition_point(|stars| stars.start <= at);
        let secret = self.stars[..next].last();
        if secret.is_some_and(|stars| at < stars.end) {
            hex.push_str("**");
            return;
        }

        let _ = write!(hex, "{:02x}", self.bytes[at]);
    }

    pub fn hide(&mut self, range: Range<usize>) {
        if range.is_empty() {
            return;
        }

        let mut range = range;
        while let Some(last) = self.stars.last()
            && range.start <= last.end
        {
            range = range.start.min(last.start)..range.end.max(last.end);
            self.stars.pop();
        }
        self.stars.push(range);
    }

    /// Hides the secrets that somebody just read from the bytes in `place`.
    pub fn hide_secrets(&mut self, secrets: Vec<Range<usize>>, place: Range<usize>) {
        let start = self.bytes.as_ptr() as usize;
        let end = start + self.bytes.len();

        for secret in secrets {
            // A handwritten type can unpack its bytes first, and then it's anywhere in there.
            if secret.start < start || secret.end > end {
                self.hide(place.clone());
            } else if !secret.is_empty() {
                self.hide(secret.start - start..secret.end - start);
            }
        }
    }

    /// Prints where it stopped, and with `snapshot` every byte that isn't in there yet.
    pub fn finish(&mut self, result: Result<(), Stop>) {
        let stuck = match result {
            Ok(()) | Err(Stop::Passed) => None,
            Err(Stop::Stuck(error)) => Some(error),
        };

        match (self.refusal.take(), stuck) {
            (None, None) => {}
            (None, Some(error)) => self.stuck(&error),
            (Some(refusal), Some(error))
                if refusal.at > self.start || refusal.reason == reason(&error) =>
            {
                self.stuck(&refusal.error);
            }
            (Some(refusal), _) => self.refused(&refusal),
        }

        if self.snapshot && self.shortened {
            self.dump();
        }
    }

    /// Why, without what it found there when that can be a part of a secret.
    fn why(&self, error: &PakError) -> String {
        match &error.reason {
            _ if self.cover == Cover::Nothing => reason(error),
            PakReason::Refused { .. } => "its error can have the secret in it".into(),
            PakReason::Invalid { msg, .. } => msg.to_string(),
            PakReason::MaxLen { max, unit, .. } => format!("too many {unit}, max {max}"),
            PakReason::TooDeep { .. }
            | PakReason::TooMuchMemory { .. }
            | PakReason::Allocation { .. }
            | PakReason::Truncated => reason(error),
        }
    }

    fn stuck(&mut self, error: &PakError) {
        let reason = self.why(error);
        let rest = self.rest(self.start);
        let path = trimmed(&self.path);
        let colon = if path.is_empty() { "" } else { ": " };
        let _ = writeln!(
            self.output,
            "offset {}: expected {path}{colon}{} ({reason}), rest: {rest}",
            self.start, self.expected
        );
    }

    /// A mistake in the rows of a table, when `error` is what decode ran into.
    pub fn suspect(&mut self, error: PakError) -> Result<(), Stop> {
        let Some(refusal) = &self.refusal else {
            return Err(error.into());
        };

        if self.suspect.is_none() && refusal.reason == reason(&error) {
            self.suspect = Some(Suspect {
                error,
                path: self.path.clone(),
                expected: self.expected.clone(),
                start: self.start,
                output: self.output.len(),
            });
        }
        Ok(())
    }

    /// Everything else in the table was fine, so it was the suspect.
    pub fn blame_suspect(&mut self) -> Result<(), Stop> {
        let Some(suspect) = self.suspect.take() else {
            return Ok(());
        };

        self.output.truncate(suspect.output);
        self.path = suspect.path;
        self.expected = suspect.expected;
        self.start = suspect.start;
        Err(suspect.error.into())
    }

    /// The bytes were fine, but the value isn't.
    fn refused(&mut self, refusal: &Refusal) {
        if let Some(passed) = self.passed {
            self.output.truncate(passed);
        }

        let field = match refusal.error.field() {
            Some(field) => format!("{field} "),
            None => String::new(),
        };
        let reason = self.why(&refusal.error);
        let rest = self.rest(refusal.at);
        let _ = writeln!(
            self.output,
            "offset {}: refused {field}({}), rest: {rest}",
            refusal.at, reason
        );
    }

    fn rest(&mut self, at: usize) -> String {
        let count = self.bytes.len() - at;
        if count == 0 {
            return "empty".into();
        }
        if self.secret {
            self.hide(at..self.bytes.len());
            return "hidden".into();
        }

        let mut hex = self.hex(at..self.bytes.len(), 32);
        if count > 32 {
            let _ = write!(hex, " … ({count} bytes)");
        }
        hex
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

    /// Prints the first eight and the last two when there's a lot of them.
    pub fn several(
        &mut self,
        count: usize,
        what: &str,
        mut each: impl FnMut(&mut Self, usize) -> Result<(), Stop>,
    ) -> Result<(), Stop> {
        let hidden = self.hidden;
        for index in 0..count {
            if count > 11 && index == 8 {
                self.shortened = true;
                self.expect(what);
                self.line(format_args!("… {} {what} omitted", count - 10))?;
                self.hidden = true;
            }
            if count - index == 2 {
                self.hidden = hidden;
            }

            each(self, index)?;
        }
        Ok(())
    }
}
