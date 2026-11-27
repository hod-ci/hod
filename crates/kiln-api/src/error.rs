//! Printing errors for people (CONTRIBUTING.md, "Errors"). An error's
//! `Display` says what its own layer was doing, and the error it wraps is
//! its `source()`, never both (the `std::error::Error` docs). [`Chain`]
//! prints the whole chain, joined with `": "`.

use std::error::Error;
use std::fmt;

/// An error and its sources, as `what: why: cause`. Use it wherever an
/// error is shown or logged (`tracing::warn!(error = %Chain(&e), ...)`):
/// `{e}` alone drops the causes. A boxed error goes in as `Chain(&*e)`.
pub struct Chain<'a, E: ?Sized = dyn Error + 'a>(pub &'a E);

impl<E: Error + ?Sized> fmt::Display for Chain<'_, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)?;
        let mut next = self.0.source();
        while let Some(e) = next {
            write!(f, ": {e}")?;
            next = e.source();
        }
        Ok(())
    }
}

impl<E: Error + ?Sized> fmt::Debug for Chain<'_, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct Layer(&'static str, Option<Box<dyn Error + 'static>>);

    impl fmt::Display for Layer {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(self.0)
        }
    }

    impl Error for Layer {
        fn source(&self) -> Option<&(dyn Error + 'static)> {
            self.1.as_deref()
        }
    }

    /// Displays as its source and has none of its own: a transparent
    /// wrapper (`#[error(transparent)]`).
    #[derive(Debug)]
    struct Transparent(Layer);

    impl fmt::Display for Transparent {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            self.0.fmt(f)
        }
    }

    impl Error for Transparent {
        fn source(&self) -> Option<&(dyn Error + 'static)> {
            self.0.source()
        }
    }

    #[test]
    fn joins_the_chain() {
        let io = Layer("permission denied", None);
        let read = Layer("reading /etc/kiln/key", Some(Box::new(io)));
        let start = Layer("starting the runner", Some(Box::new(read)));
        assert_eq!(
            Chain(&start).to_string(),
            "starting the runner: reading /etc/kiln/key: permission denied"
        );
        assert_eq!(Chain(&Layer("alone", None)).to_string(), "alone");
    }

    #[test]
    fn transparent_wrappers_print_once() {
        let inner = Layer("fetch", Some(Box::new(Layer("timed out", None))));
        assert_eq!(Chain(&Transparent(inner)).to_string(), "fetch: timed out");
    }
}
