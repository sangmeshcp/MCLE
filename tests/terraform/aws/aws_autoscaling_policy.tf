# verifies(L1): aws/autoscaling: PutScalingPolicy, DescribePolicies, DeletePolicy, PutScheduledUpdateGroupAction, DescribeScheduledActions, DeleteScheduledAction, PutLifecycleHook, DescribeLifecycleHooks, DeleteLifecycleHook

resource "aws_launch_template" "this" {
  name          = "mcle-asg-policy"
  image_id      = "ami-0123456789abcdef0"
  instance_type = "t3.micro"
}

resource "aws_autoscaling_group" "this" {
  name               = "mcle-asg-policy"
  min_size           = 0
  max_size           = 3
  availability_zones = ["us-east-1a"]

  launch_template {
    name = aws_launch_template.this.name
  }
}

resource "aws_autoscaling_policy" "cpu" {
  name                   = "cpu-tracking"
  autoscaling_group_name = aws_autoscaling_group.this.name
  policy_type            = "TargetTrackingScaling"

  target_tracking_configuration {
    target_value = 60

    predefined_metric_specification {
      predefined_metric_type = "ASGAverageCPUUtilization"
    }
  }
}

resource "aws_autoscaling_policy" "simple" {
  name                   = "scale-out"
  autoscaling_group_name = aws_autoscaling_group.this.name
  adjustment_type        = "ChangeInCapacity"
  scaling_adjustment     = 1
  cooldown               = 120
}

resource "aws_autoscaling_schedule" "night" {
  scheduled_action_name  = "night"
  autoscaling_group_name = aws_autoscaling_group.this.name
  min_size               = 0
  max_size               = 1
  desired_capacity       = 0
  recurrence             = "0 22 * * *"
}

resource "aws_autoscaling_lifecycle_hook" "terminating" {
  name                   = "terminating"
  autoscaling_group_name = aws_autoscaling_group.this.name
  lifecycle_transition   = "autoscaling:EC2_INSTANCE_TERMINATING"
  default_result         = "CONTINUE"
  heartbeat_timeout      = 600
}
