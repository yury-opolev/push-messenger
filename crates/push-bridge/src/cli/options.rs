//! The options of a command line: `--name value` or `--name=value`, each at most once.

use std::ffi::OsString;

/// An option, and what it needs: "a folder". One that needs nothing ("") takes no value.
pub(super) type Known = (&'static str, &'static str);

/// The arguments in two parts.
#[derive(Default)]
pub(super) struct Options {
    pub words: Vec<String>,
    values: Vec<(&'static str, OsString)>,
}

impl Options {
    /// Reads all arguments. The text of an argument is shown in an error only when it cannot
    /// be the code.
    pub fn read(mut args: impl Iterator<Item = OsString>, known: &[Known]) -> Result<Self, String> {
        let mut options = Self::default();
        while let Some(arg) = args.next() {
            let text = arg.to_string_lossy().into_owned();
            if matches!(text.as_str(), "--help" | "-h") {
                options.words.push("help".to_owned());
            } else if text.starts_with('-') {
                options.add(&text, known, &mut args)?;
            } else {
                options.words.push(text);
            }
        }
        Ok(options)
    }

    fn add(
        &mut self,
        text: &str,
        known: &[Known],
        args: &mut impl Iterator<Item = OsString>,
    ) -> Result<(), String> {
        let (name, inline) = match text.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(OsString::from(value))),
            _ => (text, None),
        };
        let (name, needs) = *known
            .iter()
            .find(|(option, _)| *option == name)
            .ok_or_else(|| unknown_option(name))?;
        if self.values.iter().any(|(given, _)| *given == name) {
            return Err(format!("{name} is given twice"));
        }
        if needs.is_empty() {
            self.values.push((name, OsString::new()));
            return match inline {
                Some(_) => Err(format!("{name} takes no value")),
                None => Ok(()),
            };
        }
        let value = inline.or_else(|| args.next());
        let value = value.filter(|value| !value.to_string_lossy().trim().is_empty());
        let value = value.ok_or_else(|| format!("{name} needs {needs}"))?;
        self.values.push((name, value));
        Ok(())
    }

    pub fn take(&mut self, name: &str) -> Option<OsString> {
        let index = self.values.iter().position(|(given, _)| *given == name)?;
        Some(self.values.swap_remove(index).1)
    }

    /// The value without blanks around it.
    pub fn take_text(&mut self, name: &str) -> Option<String> {
        let value = self.take(name)?;
        Some(value.to_string_lossy().trim().to_owned())
    }

    pub fn has(&self, name: &str) -> bool {
        self.values.iter().any(|(given, _)| *given == name)
    }
}

/// Names an unknown option. After a single dash the text is not shown: it may hold the
/// code.
fn unknown_option(name: &str) -> String {
    if name.starts_with("--") {
        format!("unknown option {name}")
    } else {
        "unknown option".to_owned()
    }
}
