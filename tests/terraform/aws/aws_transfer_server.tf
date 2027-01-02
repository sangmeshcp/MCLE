# verifies(L2): aws/transfer: CreateServer, DescribeServer, DeleteServer, CreateUser, DescribeUser, DeleteUser, ImportSshPublicKey, DeleteSshPublicKey

resource "aws_transfer_server" "this" {
  tags = { env = "test" }
}

resource "aws_iam_role" "this" {
  name = "mcle-tf-transfer"
  assume_role_policy = jsonencode({
    Version   = "2012-10-17"
    Statement = [{ Effect = "Allow", Principal = { Service = "transfer.amazonaws.com" }, Action = "sts:AssumeRole" }]
  })
}

resource "aws_transfer_user" "this" {
  server_id      = aws_transfer_server.this.id
  user_name      = "mcle"
  role           = aws_iam_role.this.arn
  home_directory = "/mcle-tf-transfer/home"
}

resource "aws_transfer_ssh_key" "this" {
  server_id = aws_transfer_server.this.id
  user_name = aws_transfer_user.this.user_name
  body      = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGtra2tra2tra2tra2tra2tra2tra2tra2tra2tra2tr"
}
