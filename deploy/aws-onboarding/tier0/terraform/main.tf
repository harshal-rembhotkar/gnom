# gnom Tier 0 — Least-Privilege Billing Read-Only IAM Role (Terraform)
# Requires zero static AWS keys and enforces mandatory sts:ExternalId to prevent confused deputy attacks.

terraform {
  required_version = ">= 1.6.0"
  required_providers {
    aws = {
      source  = "hashicorp/aws"
      version = ">= 5.0"
    }
  }
}

resource "aws_iam_role" "gnom_billing_readonly" {
  name        = var.role_name
  description = "Least-privilege read-only billing role for gnom (Tier 0)"

  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Effect = "Allow"
        Principal = {
          AWS = "arn:aws:iam::${var.gnom_host_account_id}:root"
        }
        Action = "sts:AssumeRole"
        Condition = {
          StringEquals = {
            "sts:ExternalId" = var.external_id
          }
        }
      }
    ]
  })
}

resource "aws_iam_role_policy" "gnom_tier0_billing_ro" {
  name = "gnom-tier0-billing-readonly"
  role = aws_iam_role.gnom_billing_readonly.id

  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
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
      }
    ]
  })
}
