output "gnom_role_arn" {
  description = "IAM Role ARN to enter into the gnom AWS Account Onboarding wizard."
  value       = aws_iam_role.gnom_billing_readonly.arn
}
