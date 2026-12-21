use super::{Pak, impls::FORMAT};
use alloc::{borrow::ToOwned, format, string::String, vec::Vec};
use core::{
    any::type_name,
    fmt::{Arguments, Write},
};

/// The text `assert_shape` compares, every type, field and limit that decides the bytes.
pub fn shape<T: Pak>() -> String {
    let mut text = Text {
        lines: format!("format {FORMAT}\n"),
        ..Text::default()
    };

    text.ty::<T>(None);
    text.lines
}

pub trait Shape {
    fn opaque<T: Pak>(&mut self);
    fn leaf(&mut self, name: Arguments<'_>);
    fn container(&mut self, name: Arguments<'_>);
    fn item<T: Pak>(&mut self, name: &str);
    fn record(&mut self, kind: &str, name: &str);
    fn variant(&mut self, name: &str);
    fn end_variant(&mut self);
    fn field<T: Pak>(&mut self, name: &str, max: Option<usize>);

    fn unit_variants(&mut self, name: &str, variants: &[&str]) {
        self.record("enum", name);

        for variant in variants {
            self.variant(variant);
            self.end_variant();
        }
    }
}

pub fn short_name<T>() -> String {
    let mut name = String::new();
    for part in type_name::<T>().split_inclusive(['<', '>', '(', ')', '[', ']', ',', ';', ' ', '&'])
    {
        if let Some(last) = part.rsplit("::").next() {
            name.push_str(last);
        }
    }

    name
}

#[derive(Default)]
struct Text {
    lines: String,
    path: String,
    active: Vec<(&'static str, usize)>,
    max: Option<usize>,
    columns: bool,
}
impl Text {
    fn ty<T: Pak>(&mut self, max: Option<usize>) {
        let name = type_name::<T>();
        self.max = max;
        self.columns = T::ROW.packed;

        if let Some(&(_, end)) = self.active.iter().find(|&&(ty, _)| ty == name) {
            let target = if end == 0 { "root" } else { &self.path[..end] }.to_owned();
            self.line(format_args!("recursive {target}"));
            return;
        }

        self.active.push((name, self.path.len()));
        T::wire_shape(self);
        self.active.pop();
    }

    fn line(&mut self, label: Arguments<'_>) {
        if !self.path.is_empty() {
            self.lines.push_str(&self.path);
            self.lines.push_str(": ");
        }

        let _ = self.lines.write_fmt(label);
        if let Some(max) = self.max.take() {
            let _ = write!(self.lines, " max_len = {max}");
        }
        self.lines.push('\n');
    }
}
impl Shape for Text {
    fn opaque<T: Pak>(&mut self) {
        self.line(format_args!(
            "{} VERSION = {}",
            short_name::<T>(),
            T::VERSION
        ));
    }

    fn leaf(&mut self, name: Arguments<'_>) {
        self.line(name);
    }

    fn container(&mut self, name: Arguments<'_>) {
        self.line(name);
    }

    fn item<T: Pak>(&mut self, name: &str) {
        self.field::<T>(name, None);
    }

    fn record(&mut self, kind: &str, name: &str) {
        let columns = if self.columns { " columns" } else { "" };
        self.line(format_args!("{kind} {name}{columns}"));

        if self.path.bytes().all(|byte| byte.is_ascii_digit()) {
            self.path.clear();
            self.path.push_str(name);
            if let Some((_, end)) = self.active.last_mut() {
                *end = self.path.len();
            }
        }
    }

    fn variant(&mut self, name: &str) {
        self.path.push_str("::");
        self.path.push_str(name);
        self.lines.push_str(&self.path);
        self.lines.push('\n');
    }

    fn end_variant(&mut self) {
        if let Some(end) = self.path.rfind("::") {
            self.path.truncate(end);
        }
    }

    fn field<T: Pak>(&mut self, name: &str, max: Option<usize>) {
        let end = self.path.len();
        if end > 0 {
            self.path.push('.');
        }
        self.path.push_str(name);

        self.ty::<T>(max);
        self.path.truncate(end);
    }
}
