pub mod career;
pub mod crawl;
pub mod identity;
pub mod posting;
pub mod search;
pub mod text;
pub mod time;
pub mod uri;

/// A value rejected at construction. The message is static so it can never echo the rejected input.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct Invalid(pub &'static str);

pub(crate) fn require(condition: bool, message: &'static str) -> Result<(), Invalid> {
    if condition { Ok(()) } else { Err(Invalid(message)) }
}

/// Generates the stable wire/database name of every variant and its strict inverse.
#[macro_export]
macro_rules! named_enum {
    ($(#[$meta:meta])* $vis:vis enum $name:ident { $($variant:ident => $wire:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        $vis enum $name { $($variant),+ }

        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            pub fn name(self) -> &'static str {
                match self { $(Self::$variant => $wire),+ }
            }

            pub fn from_name(name: &str) -> Option<Self> {
                match name { $($wire => Some(Self::$variant),)+ _ => None }
            }
        }
    };
}
