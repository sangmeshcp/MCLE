// Pub/Sub message -> Cloud Function -> Cloud Storage object, against MCLE.
//
// This program uses the REST clients, which MCLE serves for all of these services. The last
// step uses the Pub/Sub client that speaks gRPC.
//
// Run: mcle run --strict=L2 -- go run .
package main

import (
	"archive/zip"
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json"
	"fmt"
	"io"
	"log"
	"net/http"
	"net/url"
	"os"
	"time"

	functions "cloud.google.com/go/functions/apiv2"
	"cloud.google.com/go/functions/apiv2/functionspb"
	grpcpubsub "cloud.google.com/go/pubsub/v2"
	"cloud.google.com/go/pubsub/v2/apiv1/pubsubpb"
	"cloud.google.com/go/storage"
	"google.golang.org/api/option"
	"google.golang.org/api/pubsub/v1"
)

const function = `const functions = require('@google-cloud/functions-framework');
functions.http('shout', (req, res) => res.json({ result: req.body.text.toUpperCase() }));`

func main() {
	ctx := context.Background()
	endpoint := os.Getenv("MCLE_ENDPOINT")
	project := os.Getenv("GOOGLE_CLOUD_PROJECT")
	rest := []option.ClientOption{option.WithEndpoint(endpoint), option.WithoutAuthentication()}

	queues := must(pubsub.NewService(ctx, rest...))
	functionClient := must(functions.NewFunctionRESTClient(ctx, rest...))
	// The storage client reads STORAGE_EMULATOR_HOST, which `mcle run` sets. MCLE does not
	// serve the XML API on that host, so reads must use the JSON API.
	objects := must(storage.NewClient(ctx, storage.WithJSONReads()))
	bucket := objects.Bucket("mcle-results-go")
	check(bucket.Create(ctx, project, nil))

	topic := "projects/" + project + "/topics/jobs"
	subscription := "projects/" + project + "/subscriptions/jobs-sub"
	must(queues.Projects.Topics.Create(topic, &pubsub.Topic{}).Do())
	must(queues.Projects.Subscriptions.Create(subscription, &pubsub.Subscription{Topic: topic}).Do())

	parent := "projects/" + project + "/locations/us-central1"
	upload := must(functionClient.GenerateUploadUrl(ctx, &functionspb.GenerateUploadUrlRequest{Parent: parent}))
	put := must(http.NewRequest(http.MethodPut, upload.UploadUrl, bytes.NewReader(zipped("index.js", function))))
	put.Header.Set("Content-Type", "application/zip")
	send(put)
	creating := must(functionClient.CreateFunction(ctx, &functionspb.CreateFunctionRequest{
		Parent: parent, FunctionId: "shout",
		Function: &functionspb.Function{BuildConfig: &functionspb.BuildConfig{
			Runtime: "nodejs22", EntryPoint: "shout",
			Source: &functionspb.Source{Source: &functionspb.Source_StorageSource{StorageSource: upload.StorageSource}},
		}},
	}))
	created := must(creating.Wait(ctx))

	must(queues.Projects.Topics.Publish(topic, &pubsub.PublishRequest{Messages: []*pubsub.PubsubMessage{
		{Data: base64.StdEncoding.EncodeToString([]byte("hello"))},
	}}).Do())
	pulled := must(queues.Projects.Subscriptions.Pull(subscription, &pubsub.PullRequest{MaxMessages: 1}).Do())

	// The function's URL has its own host name, so send it to MCLE with that name as Host.
	host := must(url.Parse(created.ServiceConfig.Uri)).Host
	for _, received := range pulled.ReceivedMessages {
		text := must(base64.StdEncoding.DecodeString(received.Message.Data))
		body := must(json.Marshal(map[string]string{"text": string(text)}))
		invoke := must(http.NewRequest(http.MethodPost, endpoint, bytes.NewReader(body)))
		invoke.Host = host
		invoke.Header.Set("Content-Type", "application/json")
		var reply struct{ Result string }
		check(json.Unmarshal(send(invoke), &reply))

		writer := bucket.Object("result.txt").NewWriter(ctx)
		must(writer.Write([]byte(reply.Result)))
		check(writer.Close())
		must(queues.Projects.Subscriptions.Acknowledge(subscription,
			&pubsub.AcknowledgeRequest{AckIds: []string{received.AckId}}).Do())
	}

	reader := must(bucket.Object("result.txt").NewReader(ctx))
	defer reader.Close()
	if result := string(must(io.ReadAll(reader))); result != "HELLO" {
		log.Fatalf("unexpected result %q", result)
	}
	overGRPC(ctx, project)
	fmt.Println("gcp/go: OK")
}

// PUBSUB_EMULATOR_HOST, which `mcle run` sets, points this client at MCLE.
func overGRPC(ctx context.Context, project string) {
	client := must(grpcpubsub.NewClient(ctx, project))
	defer client.Close()
	topic := "projects/" + project + "/topics/events"
	subscription := "projects/" + project + "/subscriptions/events-sub"
	must(client.TopicAdminClient.CreateTopic(ctx, &pubsubpb.Topic{Name: topic}))
	must(client.SubscriptionAdminClient.CreateSubscription(ctx,
		&pubsubpb.Subscription{Name: subscription, Topic: topic}))
	must(client.Publisher(topic).Publish(ctx, &grpcpubsub.Message{Data: []byte("HELLO")}).Get(ctx))

	receiving, stop := context.WithTimeout(ctx, 30*time.Second)
	defer stop()
	got := ""
	check(client.Subscriber(subscription).Receive(receiving, func(_ context.Context, m *grpcpubsub.Message) {
		got = string(m.Data)
		m.Ack()
		stop()
	}))
	if got != "HELLO" {
		log.Fatalf("unexpected message %q", got)
	}
}

func send(request *http.Request) []byte {
	response := must(http.DefaultClient.Do(request))
	defer response.Body.Close()
	reply := must(io.ReadAll(response.Body))
	if response.StatusCode >= 300 {
		log.Fatalf("%s %s: %s %s", request.Method, request.URL, response.Status, reply)
	}
	return reply
}

func zipped(name, source string) []byte {
	var buffer bytes.Buffer
	archive := zip.NewWriter(&buffer)
	file := must(archive.Create(name))
	must(file.Write([]byte(source)))
	check(archive.Close())
	return buffer.Bytes()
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
