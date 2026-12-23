//! `Refineable` trait for composable partial overrides on themes and palettes.

/// A type that can be refined in-place by applying a partial override layer.
pub trait Refineable {
    /// Partial representation whose `Some` fields override `self`.
    type Refinement;

    /// Apply every set field of `refinement` on top of `self`.
    fn refine(&mut self, refinement: &Self::Refinement);

    /// Return a refined clone without mutating `self`.
    fn refined(&self, refinement: &Self::Refinement) -> Self
    where
        Self: Clone,
    {
        let mut copy = self.clone();
        copy.refine(refinement);
        copy
    }
}

/// Generate a partial override struct and [`Refineable`] implementation for a flat struct.
#[macro_export]
macro_rules! impl_refineable_struct {
    (
        $(#[$meta:meta])*
        pub struct $override_name:ident for $target:ident {
            $(
                $(#[$fmeta:meta])*
                pub $field:ident : $ty:ty
            ),* $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Clone, Debug, Default, PartialEq)]
        pub struct $override_name {
            $(
                $(#[$fmeta])*
                pub $field: Option<$ty>,
            )*
        }

        impl $override_name {
            pub fn is_empty(&self) -> bool {
                $(self.$field.is_none())&&*
            }
        }

        impl $crate::refine::Refineable for $target {
            type Refinement = $override_name;

            fn refine(&mut self, refinement: &Self::Refinement) {
                $(
                    if let Some(value) = &refinement.$field {
                        self.$field = value.clone();
                    }
                )*
            }
        }
    };
}
