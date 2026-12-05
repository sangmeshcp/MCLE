# verifies(L1): aws/cloudfront: CreateFunction, DescribeFunction, GetFunction, PublishFunction, DeleteFunction

resource "aws_cloudfront_function" "this" {
  name    = "mcle-rewrite"
  runtime = "cloudfront-js-2.0"
  comment = "Append index.html"
  publish = true
  code    = <<-JS
    function handler(event) {
      var request = event.request;
      if (request.uri.endsWith('/')) {
        request.uri += 'index.html';
      }
      return request;
    }
  JS
}
