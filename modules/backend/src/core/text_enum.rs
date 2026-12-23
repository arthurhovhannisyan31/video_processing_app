/// Declares an enum stored in a `TEXT` column with a CHECK constraint: lowercase serde names,
/// the OpenAPI schema, `as_str`, `Display`, `FromStr` and the sqlx traits to read and bind it.
macro_rules! text_enum {
  ($(#[$meta:meta])* $name:ident { $($variant:ident => $value:literal),+ $(,)? }) => {
    $(#[$meta])*
    #[derive(
      Debug, Clone, Copy, PartialEq, Eq, Hash, ::serde::Serialize, ::serde::Deserialize,
      ::utoipa::ToSchema,
    )]
    #[serde(rename_all = "lowercase")]
    pub enum $name {
      $($variant),+
    }

    impl $name {
      pub const fn as_str(self) -> &'static str {
        match self {
          $(Self::$variant => $value),+
        }
      }
    }

    impl ::std::fmt::Display for $name {
      fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        f.write_str(self.as_str())
      }
    }

    impl ::std::str::FromStr for $name {
      type Err = $crate::core::error::DomainError;

      fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
          $($value => Ok(Self::$variant),)+
          _ => Err($crate::core::error::DomainError::Internal(format!(
            "unknown {} value: {value}",
            stringify!($name)
          ))),
        }
      }
    }

    impl ::sqlx::Type<::sqlx::Postgres> for $name {
      fn type_info() -> ::sqlx::postgres::PgTypeInfo {
        <&str as ::sqlx::Type<::sqlx::Postgres>>::type_info()
      }

      fn compatible(ty: &::sqlx::postgres::PgTypeInfo) -> bool {
        <&str as ::sqlx::Type<::sqlx::Postgres>>::compatible(ty)
      }
    }

    impl ::sqlx::Encode<'_, ::sqlx::Postgres> for $name {
      fn encode_by_ref(
        &self,
        buf: &mut ::sqlx::postgres::PgArgumentBuffer,
      ) -> Result<::sqlx::encode::IsNull, ::sqlx::error::BoxDynError> {
        <&str as ::sqlx::Encode<::sqlx::Postgres>>::encode(self.as_str(), buf)
      }
    }

    impl<'r> ::sqlx::Decode<'r, ::sqlx::Postgres> for $name {
      fn decode(
        value: ::sqlx::postgres::PgValueRef<'r>,
      ) -> Result<Self, ::sqlx::error::BoxDynError> {
        let value = <&str as ::sqlx::Decode<::sqlx::Postgres>>::decode(value)?;
        Ok(value.parse()?)
      }
    }
  };
}

pub(crate) use text_enum;
