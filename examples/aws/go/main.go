// SQS message -> Lambda function -> S3 object, against MCLE.
//
// Run: mcle run --strict=L2 -- go run .
package main

import (
	"archive/zip"
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"log"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/config"
	"github.com/aws/aws-sdk-go-v2/service/lambda"
	lambdatypes "github.com/aws/aws-sdk-go-v2/service/lambda/types"
	"github.com/aws/aws-sdk-go-v2/service/s3"
	"github.com/aws/aws-sdk-go-v2/service/sqs"
)

const handler = `
def handler(event, context):
    return {"result": event["text"].upper()}
`

func zipped(name, source string) []byte {
	var buffer bytes.Buffer
	archive := zip.NewWriter(&buffer)
	file := must(archive.Create(name))
	must(file.Write([]byte(source)))
	check(archive.Close())
	return buffer.Bytes()
}

func main() {
	ctx := context.Background()
	// AWS_ENDPOINT_URL, set by `mcle run`, points every client at the emulator.
	cfg := must(config.LoadDefaultConfig(ctx))
	objects := s3.NewFromConfig(cfg, func(o *s3.Options) { o.UsePathStyle = true })
	queues := sqs.NewFromConfig(cfg)
	functions := lambda.NewFromConfig(cfg)

	must(objects.CreateBucket(ctx, &s3.CreateBucketInput{Bucket: aws.String("results")}))
	queue := must(queues.CreateQueue(ctx, &sqs.CreateQueueInput{QueueName: aws.String("jobs")})).QueueUrl
	must(functions.CreateFunction(ctx, &lambda.CreateFunctionInput{
		FunctionName: aws.String("shout"),
		Runtime:      lambdatypes.RuntimePython312,
		Handler:      aws.String("app.handler"),
		Role:         aws.String("arn:aws:iam::000000000000:role/lambda"),
		Code:         &lambdatypes.FunctionCode{ZipFile: zipped("app.py", handler)},
	}))
	waiter := lambda.NewFunctionActiveV2Waiter(functions)
	check(waiter.Wait(ctx, &lambda.GetFunctionInput{FunctionName: aws.String("shout")}, 30*time.Second))

	must(queues.SendMessage(ctx, &sqs.SendMessageInput{QueueUrl: queue, MessageBody: aws.String("hello")}))
	received := must(queues.ReceiveMessage(ctx, &sqs.ReceiveMessageInput{QueueUrl: queue, WaitTimeSeconds: 5}))
	for _, message := range received.Messages {
		payload := must(json.Marshal(map[string]string{"text": *message.Body}))
		invoked := must(functions.Invoke(ctx, &lambda.InvokeInput{FunctionName: aws.String("shout"), Payload: payload}))
		var reply struct{ Result string }
		check(json.Unmarshal(invoked.Payload, &reply))
		must(objects.PutObject(ctx, &s3.PutObjectInput{
			Bucket: aws.String("results"), Key: aws.String("result.txt"), Body: bytes.NewReader([]byte(reply.Result)),
		}))
		must(queues.DeleteMessage(ctx, &sqs.DeleteMessageInput{QueueUrl: queue, ReceiptHandle: message.ReceiptHandle}))
	}

	object := must(objects.GetObject(ctx, &s3.GetObjectInput{Bucket: aws.String("results"), Key: aws.String("result.txt")}))
	defer object.Body.Close()
	if result := string(must(io.ReadAll(object.Body))); result != "HELLO" {
		log.Fatalf("unexpected result %q", result)
	}
	fmt.Println("aws/go: OK")
}

func check(err error) {
	if err != nil {
		log.Fatal(err)
	}
}

func must[T any](value T, err error) T {
	check(err)
	return value
}
