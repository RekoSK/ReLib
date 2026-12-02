use std::fmt;

/// Lightweight error type returned by `reko-lib` D-Bus and serialization helpers.
///
/// Implements [`std::error::Error`] so `?` works in functions returning `anyhow::Result`,
/// and [`From<Error>`] for [`String`] so `?` also works in functions returning `Result<T, String>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error(pub String);

impl Error {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<String> for Error {
    fn from(message: String) -> Self {
        Self(message)
    }
}

impl From<&str> for Error {
    fn from(message: &str) -> Self {
        Self(message.to_owned())
    }
}

impl From<Error> for String {
    fn from(err: Error) -> Self {
        err.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_cleanly_to_string_and_std_error() {
        fn returns_string() -> Result<(), String> {
            Err(Error::new("boom"))?;
            Ok(())
        }

        fn returns_box_error() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            Err(Error::new("boom"))?;
            Ok(())
        }

        assert_eq!(returns_string().unwrap_err(), "boom");
        assert_eq!(returns_box_error().unwrap_err().to_string(), "boom");
    }
}
