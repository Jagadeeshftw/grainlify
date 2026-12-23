//! Shared validation for human-readable escrow identifiers.

use soroban_sdk::Env;

/// Maximum length for bounty types and short identifiers.
const MAX_TAG_LEN: u32 = 50;

/// Validates a tag, type, or short identifier.
pub fn validate_tag(
    _env: &Env,
    tag: &soroban_sdk::String,
    _field_name: &str,
) -> Result<(), crate::Error> {
    if tag.len() > MAX_TAG_LEN {
        return Err(crate::Error::FieldTooLong);
    }

    if tag.len() == 0 {
        return Err(crate::Error::EmptyField);
    }

    Ok(())
}
