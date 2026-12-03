# verifies(L1): aws/ecs: DeregisterTaskDefinition, DescribeTaskDefinition, RegisterTaskDefinition

resource "aws_ecs_task_definition" "this" {
  family                   = "mcle-tf-task"
  requires_compatibilities = ["FARGATE"]
  network_mode             = "awsvpc"
  cpu                      = "256"
  memory                   = "512"
  container_definitions = jsonencode([{
    name      = "app"
    image     = "public.ecr.aws/nginx/nginx:latest"
    essential = true
  }])
}
