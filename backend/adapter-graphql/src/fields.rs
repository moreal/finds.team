use necrassrs::{Field, GraphQLInput, ResolverError, Stored};

pub type Args<F> = <F as Field>::Args;
pub type Resolved<T> = Result<T, ResolverError>;

pub fn optional<T>(input: GraphQLInput<T>) -> Option<T> {
    match input {
        GraphQLInput::Value(value) => Some(value),
        GraphQLInput::Undefined | GraphQLInput::Null => None,
    }
}

pub fn stored<T>(value: crate::error::Result<T>) -> Stored<T> {
    match value {
        Ok(value) => Stored::Value(value),
        Err(failure) => Stored::Error(failure.into()),
    }
}

macro_rules! resolve_by_cloning {
    ($($object:ident { $($field:ident: $output:ty),+ $(,)? })+) => {$($(
        impl necrassrs::Resolver<crate::generated::fields::$object::$field, crate::RequestScope> for $object {
            type Output = $output;

            async fn resolve(
                &self,
                _: &crate::RequestScope,
                _: crate::fields::Args<crate::generated::fields::$object::$field>,
            ) -> crate::fields::Resolved<$output> {
                Ok(self.$field.clone())
            }
        }
    )+)+};
}
