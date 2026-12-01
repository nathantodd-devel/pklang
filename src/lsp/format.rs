//! Checking the arguments of printf-style calls against their format
//! strings, for the C functions whose doc comment has an `@CFormat` tag:
//!
//! ```text
//! /// @CFormat {format}
//! pub extern "C" fn printf(format: u8[?], ...) -> s32;
//! ```
//!
//! `{format}` names the format string's parameter; without it, it's the last
//! one before `...`. Each conversion like `%d` is matched against its
//! argument's type after C's promotions, so `printf("%d", n)` with a `u64` `n`
//! suggests `%llu` instead.

use crate::checker::{CheckedProgram, Type};

/// A problem with a format string or its arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatProblem {
    pub place: Place,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// Characters `start..end` of the format string's source text, quotes
    /// included.
    Format { start: usize, end: usize },
    /// The extra argument at this index (0 is the first after the format).
    Argument(usize),
}

/// The parameter `doc`'s `@CFormat` tag names, if it has one: `Some(None)`
/// for a bare `@CFormat`.
pub fn format_parameter(doc: &str) -> Option<Option<String>> {
    doc.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("@CFormat")?;
        if rest.starts_with(|c: char| c.is_alphanumeric()) {
            return None;
        }
        let name = rest
            .trim()
            .strip_prefix('{')
            .and_then(|rest| rest.split_once('}'))
            .map(|(name, _)| name.trim().to_owned());
        Some(name)
    })
}

/// What a value passed to `...` is in C, after the default promotions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Passed {
    Int {
        bits: u8,
        signed: bool,
        size: bool,
    },
    Float,
    /// A `u8` array, or a pointer to `u8`s: a string.
    Bytes,
    Pointer,
}

/// What a conversion takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wanted {
    Int { bits: u8 },
    Float,
    String,
    Pointer,
}

impl Wanted {
    fn accepts(self, passed: Passed) -> bool {
        match (self, passed) {
            (Wanted::Int { bits }, Passed::Int { bits: passed, .. }) => bits == passed,
            (Wanted::Float, Passed::Float) => true,
            // Any pointer might point at characters
            (Wanted::String | Wanted::Pointer, Passed::Bytes | Passed::Pointer) => true,
            _ => false,
        }
    }

    fn describe(self) -> &'static str {
        match self {
            Wanted::Int { bits: 32 } => "a 32-bit integer (s32 or u32; narrower ones are promoted)",
            Wanted::Int { .. } => "a 64-bit integer (s64, u64 or usize)",
            Wanted::Float => "a float (f32 or f64)",
            Wanted::String => "a string (u8[?])",
            Wanted::Pointer => "a pointer",
        }
    }
}

/// A `%...` conversion in a format string.
struct Conversion {
    /// Characters of the source text, quotes included.
    start: usize,
    end: usize,
    /// What the conversion takes, in order: a `*` width or precision takes
    /// an `s32` before the value.
    wants: Vec<Wanted>,
    letter: char,
    text: String,
    /// Why it's invalid, if it is.
    invalid: Option<String>,
}

/// The conversions in `raw`, a string literal's source text with its quotes.
fn conversions(raw: &str) -> Vec<Conversion> {
    let chars: Vec<char> = raw.chars().collect();
    let mut found = Vec::new();
    let mut index = 1;
    while index + 1 < chars.len() {
        match chars[index] {
            // Escapes don't hide a `%` but mustn't start one
            '\\' => index += 2,
            '%' => {
                let start = index;
                index += 1;
                let mut wants = Vec::new();
                while matches!(chars.get(index), Some('-' | '+' | ' ' | '#' | '0' | '\'')) {
                    index += 1;
                }
                for part in 0..2 {
                    if part == 1 {
                        if chars.get(index) != Some(&'.') {
                            break;
                        }
                        index += 1;
                    }
                    if chars.get(index) == Some(&'*') {
                        wants.push(Wanted::Int { bits: 32 });
                        index += 1;
                    }
                    while chars.get(index).is_some_and(char::is_ascii_digit) {
                        index += 1;
                    }
                }
                let length_start = index;
                while matches!(
                    chars.get(index),
                    Some('h' | 'l' | 'j' | 'z' | 't' | 'L' | 'q')
                ) {
                    index += 1;
                }
                let length: String = chars[length_start..index].iter().collect();
                let Some(&letter) = chars.get(index).filter(|&&c| c != '"') else {
                    found.push(Conversion {
                        start,
                        end: index,
                        wants,
                        letter: '%',
                        text: chars[start..index].iter().collect(),
                        invalid: Some("The conversion is unfinished".to_owned()),
                    });
                    break;
                };
                index += 1;
                let text: String = chars[start..index].iter().collect();
                let int_bits = match length.as_str() {
                    "" | "h" | "hh" => Some(32),
                    "l" | "ll" | "q" | "j" | "z" | "t" => Some(64),
                    _ => None,
                };
                let mut invalid = None;
                match letter {
                    '%' if length.is_empty() && wants.is_empty() && index == start + 2 => continue,
                    'd' | 'i' | 'u' | 'o' | 'x' | 'X' | 'c' => match int_bits {
                        Some(bits) => wants.push(Wanted::Int { bits }),
                        None => {
                            invalid = Some(format!("'{length}' isn't a length for '%{letter}'"))
                        }
                    },
                    'f' | 'F' | 'e' | 'E' | 'g' | 'G' | 'a' | 'A' => {
                        if length == "L" {
                            invalid = Some("pklang has no long double; drop the 'L'".to_owned());
                        }
                        wants.push(Wanted::Float);
                    }
                    's' => wants.push(Wanted::String),
                    'p' | 'n' => wants.push(Wanted::Pointer),
                    // glibc's `%m` prints `strerror(errno)` and takes nothing
                    'm' => {}
                    _ => invalid = Some(format!("'{text}' isn't a conversion")),
                }
                found.push(Conversion {
                    start,
                    end: index,
                    wants,
                    letter,
                    text,
                    invalid,
                });
            }
            _ => index += 1,
        }
    }
    found
}

/// What a value of `ty` is when passed to `...`, or `None` if that's unknown
/// or not allowed (which the checker reports).
fn passed(ty: &Type, program: &CheckedProgram) -> Option<Passed> {
    let byte = |ty: &Type| matches!(ty, Type::Int(int) if int.bits == 8 && !int.pointer_sized);
    Some(match ty {
        Type::Int(int) if int.pointer_sized => Passed::Int {
            bits: 64,
            signed: int.signed,
            size: true,
        },
        Type::Int(int) if int.bits < 32 => Passed::Int {
            bits: 32,
            signed: true,
            size: false,
        },
        Type::Int(int) => Passed::Int {
            bits: int.bits,
            signed: int.signed,
            size: false,
        },
        Type::UntypedInt(_) | Type::Bool => Passed::Int {
            bits: 32,
            signed: true,
            size: false,
        },
        Type::Enum(id) => {
            let definition = &program.enums[*id];
            if definition.has_data() {
                return None;
            }
            match &definition.backing_type {
                Some(backing) => return passed(backing, program),
                None => Passed::Int {
                    bits: 32,
                    signed: true,
                    size: false,
                },
            }
        }
        Type::Float(_) | Type::UntypedFloat => Passed::Float,
        Type::Array { element, .. } | Type::Pointer(element) | Type::Reference(element)
            if byte(element) =>
        {
            Passed::Bytes
        }
        Type::Array { .. } | Type::Pointer(_) | Type::Reference(_) | Type::Function { .. } => {
            Passed::Pointer
        }
        // `%s` with a `?u8[?]` is a string that may be NULL
        Type::Optional(inner) => return passed(inner, program),
        _ => return None,
    })
}

/// The conversion that fits a value passed as `passed`, keeping `letter` if
/// it's a hex or octal one that fits too.
fn suggestion(passed: Passed, letter: char) -> String {
    match passed {
        Passed::Int { bits, signed, size } => {
            let letter = match letter {
                'x' | 'X' | 'o' => letter,
                'c' if bits == 32 => 'c',
                _ if signed => 'd',
                _ => 'u',
            };
            let length = match (bits, size) {
                (_, true) => "z",
                (64, false) => "ll",
                _ => "",
            };
            format!("%{length}{letter}")
        }
        Passed::Float => match letter {
            'f' | 'F' | 'e' | 'E' | 'g' | 'G' | 'a' | 'A' => format!("%{letter}"),
            _ => "%f".to_owned(),
        },
        Passed::Bytes => "%s".to_owned(),
        Passed::Pointer => "%p".to_owned(),
    }
}

/// Checks the arguments passed after a format string, given as its source
/// text `raw` with quotes, against it.
pub fn check(raw: &str, arguments: &[Type], program: &CheckedProgram) -> Vec<FormatProblem> {
    let mut problems = Vec::new();
    let mut next = 0;
    for conversion in conversions(raw) {
        let place = Place::Format {
            start: conversion.start,
            end: conversion.end,
        };
        if let Some(message) = &conversion.invalid {
            problems.push(FormatProblem {
                place,
                message: message.clone(),
            });
            // Its arguments can't be known, so the rest can't be checked
            return problems;
        }
        for wanted in &conversion.wants {
            let Some(argument) = arguments.get(next) else {
                problems.push(FormatProblem {
                    place,
                    message: format!("'{}' has no argument to format", conversion.text),
                });
                return problems;
            };
            next += 1;
            let Some(passed) = passed(argument, program) else {
                continue;
            };
            if !wanted.accepts(passed) {
                let found = program.type_name(argument);
                let fix = suggestion(passed, conversion.letter);
                problems.push(FormatProblem {
                    place,
                    message: format!(
                        "'{}' expects {}, but argument {next} is '{found}'; use '{fix}'",
                        conversion.text,
                        wanted.describe(),
                    ),
                });
            }
        }
    }
    for index in next..arguments.len() {
        problems.push(FormatProblem {
            place: Place::Argument(index),
            message: "This argument isn't used by the format string".to_owned(),
        });
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checker::IntType;

    fn messages(raw: &str, arguments: &[Type]) -> Vec<String> {
        check(raw, arguments, &CheckedProgram::default())
            .into_iter()
            .map(|problem| problem.message)
            .collect()
    }

    fn int(signed: bool, bits: u8) -> Type {
        Type::Int(IntType::new(signed, bits))
    }

    fn string() -> Type {
        Type::Array {
            element: Box::new(int(false, 8)),
            size: Some(4),
        }
    }

    #[test]
    fn matching_arguments() {
        let arguments = [
            int(true, 32),
            int(false, 64),
            Type::Int(IntType::USIZE),
            Type::Float(32),
            string(),
            int(false, 8),
            Type::void_pointer(),
        ];
        assert!(messages(r#""%d %llu %zu %.2f %s %c %p %% %m\n""#, &arguments).is_empty());
        // `*` takes the width first
        assert!(messages(r#""%*d""#, &[int(true, 32), int(true, 16)]).is_empty());
    }

    #[test]
    fn mismatches_suggest_a_conversion() {
        assert_eq!(
            messages(r#""%d""#, &[int(false, 64)]),
            [
                "'%d' expects a 32-bit integer (s32 or u32; narrower ones are promoted), but argument 1 is 'u64'; use '%llu'"
            ]
        );
        assert_eq!(
            messages(
                r#""%x %d %s %d""#,
                &[int(true, 64), Type::Float(64), int(true, 32), string()]
            ),
            [
                "'%x' expects a 32-bit integer (s32 or u32; narrower ones are promoted), but argument 1 is 's64'; use '%llx'",
                "'%d' expects a 32-bit integer (s32 or u32; narrower ones are promoted), but argument 2 is 'f64'; use '%f'",
                "'%s' expects a string (u8[?]), but argument 3 is 's32'; use '%d'",
                "'%d' expects a 32-bit integer (s32 or u32; narrower ones are promoted), but argument 4 is 'u8[4]'; use '%s'",
            ]
        );
        assert_eq!(
            messages(r#""%lu""#, &[Type::Int(IntType::USIZE)]),
            Vec::<String>::new()
        );
    }

    #[test]
    fn argument_counts() {
        assert_eq!(
            messages(r#""%d and %d""#, &[int(true, 32)]),
            ["'%d' has no argument to format"]
        );
        let problems = check(
            r#""%d""#,
            &[int(true, 32), int(true, 32)],
            &CheckedProgram::default(),
        );
        assert_eq!(problems[0].place, Place::Argument(1));
    }

    #[test]
    fn invalid_conversions() {
        assert_eq!(messages(r#""%k""#, &[]), ["'%k' isn't a conversion"]);
        assert_eq!(
            messages(r#""%Lf""#, &[Type::Float(64)]),
            ["pklang has no long double; drop the 'L'"]
        );
        assert_eq!(messages(r#""50%""#, &[]), ["The conversion is unfinished"]);
    }

    #[test]
    fn places_count_characters_of_the_source() {
        let problems = check(r#""a\n%d""#, &[Type::Float(64)], &CheckedProgram::default());
        assert_eq!(problems[0].place, Place::Format { start: 4, end: 6 });
    }

    #[test]
    fn tags() {
        assert_eq!(
            format_parameter("Prints.\n@CFormat {format}"),
            Some(Some("format".to_owned()))
        );
        assert_eq!(format_parameter("@CFormat"), Some(None));
        assert_eq!(format_parameter("@CFormatted"), None);
        assert_eq!(format_parameter("Prints."), None);
    }
}
