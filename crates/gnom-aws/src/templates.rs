use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OnboardingTemplates {
    pub permission_tier: String,
    pub host_aws_account_id: String,
    pub external_id: String,
    pub terraform_hcl: String,
    pub cloudformation_yaml: String,
}

/// Renders least-privilege Tier 0 read-only Terraform and CloudFormation templates
/// with mandatory `sts:ExternalId` condition for customer AWS onboarding.
pub fn render_tier0_templates(host_aws_account_id: &str, external_id: &str) -> OnboardingTemplates {
    let terraform_hcl = format!(
        r#"# gnom Tier 0 — Least-Privilege Billing Read-Only IAM Role
resource "aws_iam_role" "gnom_billing_readonly" {{
  name = "gnom-billing-readonly"

  assume_role_policy = jsonencode({{
    Version = "2012-10-17"
    Statement = [
      {{
        Effect = "Allow"
        Principal = {{
          AWS = "arn:aws:iam::{host_aws_account_id}:root"
        }}
        Action = "sts:AssumeRole"
        Condition = {{
          StringEquals = {{
            "sts:ExternalId" = "{external_id}"
          }}
        }}
      }}
    ]
  }})
}}

resource "aws_iam_role_policy" "gnom_tier0_billing_ro" {{
  name = "gnom-tier0-billing-readonly"
  role = aws_iam_role.gnom_billing_readonly.id

  policy = jsonencode({{
    Version = "2012-10-17"
    Statement = [
      {{
        Sid    = "GnomCostExplorerReadOnly"
        Effect = "Allow"
        Action = [
          "ce:GetCostAndUsage",
          "ce:GetDimensionValues",
          "ce:GetTags",
          "ce:GetAnomalies",
          "organizations:DescribeOrganization",
          "organizations:ListAccounts"
        ]
        Resource = "*"
      }}
    ]
  }})
}}

output "gnom_role_arn" {{
  value = aws_iam_role.gnom_billing_readonly.arn
}}
"#
    );

    let cloudformation_yaml = format!(
        r#"AWSTemplateFormatVersion: '2010-09-09'
Description: gnom Tier 0 Least-Privilege Billing Read-Only IAM Role
Resources:
  GnomBillingReadOnlyRole:
    Type: AWS::IAM::Role
    Properties:
      RoleName: gnom-billing-readonly
      AssumeRolePolicyDocument:
        Version: '2012-10-17'
        Statement:
          - Effect: Allow
            Principal:
              AWS: arn:aws:iam::{host_aws_account_id}:root
            Action: sts:AssumeRole
            Condition:
              StringEquals:
                sts:ExternalId: {external_id}
      Policies:
        - PolicyName: gnom-tier0-billing-readonly
          PolicyDocument:
            Version: '2012-10-17'
            Statement:
              - Sid: GnomCostExplorerReadOnly
                Effect: Allow
                Action:
                  - ce:GetCostAndUsage
                  - ce:GetDimensionValues
                  - ce:GetTags
                  - ce:GetAnomalies
                  - organizations:DescribeOrganization
                  - organizations:ListAccounts
                Resource: '*'
Outputs:
  GnomRoleArn:
    Description: Paste this Role ARN into gnom
    Value: !GetAtt GnomBillingReadOnlyRole.Arn
"#
    );

    OnboardingTemplates {
        permission_tier: "tier0_billing_ro".to_owned(),
        host_aws_account_id: host_aws_account_id.to_owned(),
        external_id: external_id.to_owned(),
        terraform_hcl,
        cloudformation_yaml,
    }
}
