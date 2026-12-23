# verifies(L1): aws/bedrock: ListFoundationModels

data "aws_bedrock_foundation_models" "all" {}

data "aws_bedrock_foundation_models" "anthropic" {
  by_provider = "anthropic"
}

output "models" {
  value = length(data.aws_bedrock_foundation_models.anthropic.model_summaries)

  precondition {
    condition     = length(data.aws_bedrock_foundation_models.anthropic.model_summaries) < length(data.aws_bedrock_foundation_models.all.model_summaries)
    error_message = "the provider filter returned every model"
  }
}
