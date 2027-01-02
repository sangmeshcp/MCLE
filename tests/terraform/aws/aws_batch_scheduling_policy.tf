# verifies(L1): aws/batch: CreateSchedulingPolicy, DescribeSchedulingPolicies, DeleteSchedulingPolicy
resource "aws_batch_scheduling_policy" "test" {
  name = "tf-fair"

  fair_share_policy {
    compute_reservation = 1
    share_decay_seconds = 3600

    share_distribution {
      share_identifier = "team*"
      weight_factor    = 0.5
    }
  }
}
