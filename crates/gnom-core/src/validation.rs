use rand::Rng;

use crate::error::{DomainError, FieldError};

/// Validates an AWS IAM Role ARN (`arn:aws(-cn|-us-gov)?:iam::<12 digits>:role/<path>`).
pub fn validate_aws_role_arn(arn: &str) -> Result<String, DomainError> {
    let trimmed = arn.trim();
    let Some(rest) = trimmed
        .strip_prefix("arn:aws:iam::")
        .or_else(|| trimmed.strip_prefix("arn:aws-cn:iam::"))
        .or_else(|| trimmed.strip_prefix("arn:aws-us-gov:iam::"))
    else {
        return Err(DomainError::validation_fields(
            "invalid AWS IAM role ARN",
            vec![FieldError {
                field: "role_arn".to_owned(),
                message: "must start with arn:aws:iam::, arn:aws-cn:iam::, or arn:aws-us-gov:iam::"
                    .to_owned(),
            }],
        ));
    };

    let Some((account_id, role_part)) = rest.split_once(":role/") else {
        return Err(DomainError::validation_fields(
            "invalid AWS IAM role ARN",
            vec![FieldError {
                field: "role_arn".to_owned(),
                message: "must include :<12-digit-account-id>:role/<role-name>".to_owned(),
            }],
        ));
    };

    if validate_aws_account_id(account_id).is_err() {
        return Err(DomainError::validation_fields(
            "invalid AWS account ID in role ARN",
            vec![FieldError {
                field: "role_arn".to_owned(),
                message: "account ID segment must be exactly 12 ASCII digits".to_owned(),
            }],
        ));
    }

    let valid_role_chars = |c: char| {
        c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '=' | ',' | '.' | '@' | '/' | '-')
    };
    if role_part.is_empty()
        || role_part.len() > 512
        || role_part.starts_with('/')
        || role_part.ends_with('/')
        || !role_part.chars().all(valid_role_chars)
    {
        return Err(DomainError::validation_fields(
            "invalid IAM role name in ARN",
            vec![FieldError {
                field: "role_arn".to_owned(),
                message: "role path/name must be 1-512 valid IAM role characters".to_owned(),
            }],
        ));
    }

    Ok(account_id.to_owned())
}

/// Validates a 12-digit AWS account ID.
pub fn validate_aws_account_id(account_id: &str) -> Result<(), DomainError> {
    if account_id.len() == 12 && account_id.bytes().all(|b| b.is_ascii_digit()) {
        Ok(())
    } else {
        Err(DomainError::validation(
            "AWS account ID must be exactly 12 ASCII digits",
        ))
    }
}

/// Validates an organization slug (`^[a-z0-9][a-z0-9-]{1,61}[a-z0-9]$`).
pub fn validate_tenant_slug(slug: &str) -> Result<(), DomainError> {
    let valid = (3..=63).contains(&slug.len())
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !slug.starts_with('-')
        && !slug.ends_with('-')
        && !slug.contains("--");
    if valid {
        Ok(())
    } else {
        Err(DomainError::validation_fields(
            "invalid organization slug",
            vec![FieldError {
                field: "slug".to_owned(),
                message: "must be 3-63 lowercase alphanumeric characters or single hyphens"
                    .to_owned(),
            }],
        ))
    }
}

/// Generates a cryptographically random 256-bit `ExternalId` for STS `AssumeRole`.
pub fn generate_external_id() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    format!("gnom-ext-{}", hex::encode(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_role_arns() {
        let acct = validate_aws_role_arn("arn:aws:iam::123456789012:role/gnom-billing-readonly")
            .expect("valid arn");
        assert_eq!(acct, "123456789012");

        let gov = validate_aws_role_arn("arn:aws-us-gov:iam::999888777666:role/finops/gnom-ro")
            .expect("valid gov arn");
        assert_eq!(gov, "999888777666");

        assert!(validate_aws_role_arn("arn:aws:iam::12345:role/short").is_err());
        assert!(validate_aws_role_arn("arn:aws:iam::123456789012:user/not-a-role").is_err());
        assert!(validate_aws_role_arn("arn:aws:iam::123456789012:role/").is_err());
        assert!(validate_aws_role_arn("arn:aws:iam::123456789012:role/bad space").is_err());
    }

    #[test]
    fn validates_slugs() {
        assert!(validate_tenant_slug("acme-corp").is_ok());
        assert!(validate_tenant_slug("a1b").is_ok());
        assert!(validate_tenant_slug("ab").is_err());
        assert!(validate_tenant_slug("-bad").is_err());
        assert!(validate_tenant_slug("BadCase").is_err());
        assert!(validate_tenant_slug("bad--double").is_err());
    }

    #[test]
    fn generates_unique_256bit_external_ids() {
        let a = generate_external_id();
        let b = generate_external_id();
        assert_ne!(a, b);
        assert!(a.starts_with("gnom-ext-"));
        assert_eq!(a.len(), "gnom-ext-".len() + 64);
    }
}
