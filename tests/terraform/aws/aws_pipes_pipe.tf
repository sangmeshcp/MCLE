# verifies(L1): aws/pipes: CreatePipe, DescribePipe, DeletePipe

resource "aws_sqs_queue" "source" {
  name = "mcle-tf-pipe-source"
}

resource "aws_sqs_queue" "target" {
  name = "mcle-tf-pipe-target"
}

resource "aws_pipes_pipe" "this" {
  name     = "mcle-tf-pipe"
  role_arn = "arn:aws:iam::000000000000:role/pipes"
  source   = aws_sqs_queue.source.arn
  target   = aws_sqs_queue.target.arn

  source_parameters {
    sqs_queue_parameters {
      batch_size = 5
    }
    filter_criteria {
      filter {
        pattern = jsonencode({ body = { kind = ["order"] } })
      }
    }
  }

  target_parameters {
    input_template = "{\"order\": <$.body>}"
  }

  tags = { env = "test" }
}
