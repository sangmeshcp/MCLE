// Queue message -> Azure Function (HTTP trigger) -> blob, against MCLE.
//
// Azure Functions run HTTP triggers only in MCLE, so this program reads the queue and calls
// the function itself.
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
	"net/http"
	"net/url"
	"os"

	"github.com/Azure/azure-sdk-for-go/sdk/azcore/arm"
	"github.com/Azure/azure-sdk-for-go/sdk/azcore/cloud"
	"github.com/Azure/azure-sdk-for-go/sdk/azcore/policy"
	"github.com/Azure/azure-sdk-for-go/sdk/azcore/to"
	"github.com/Azure/azure-sdk-for-go/sdk/azidentity"
	"github.com/Azure/azure-sdk-for-go/sdk/resourcemanager/appservice/armappservice/v4"
	"github.com/Azure/azure-sdk-for-go/sdk/resourcemanager/storage/armstorage"
	"github.com/Azure/azure-sdk-for-go/sdk/storage/azblob"
	"github.com/Azure/azure-sdk-for-go/sdk/storage/azqueue"
)

const function = `module.exports = async function (context, req) {
  context.res = { status: 200, body: { result: req.body.text.toUpperCase() } };
};`

const bindings = `{"bindings": [
  {"type": "httpTrigger", "direction": "in", "name": "req", "methods": ["post"], "authLevel": "anonymous"},
  {"type": "http", "direction": "out", "name": "res"}]}`

const (
	group   = "demo"
	account = "mcledemogo"
	app     = "mcle-demo-go"
)

func main() {
	ctx := context.Background()
	config := cloud.Configuration{
		ActiveDirectoryAuthorityHost: os.Getenv("AZURE_AUTHORITY_HOST"),
		Services: map[cloud.ServiceName]cloud.ServiceConfiguration{
			cloud.ResourceManager: {
				Endpoint: os.Getenv("AZURE_RESOURCE_MANAGER_ENDPOINT"),
				Audience: "https://management.azure.com",
			},
		},
	}
	// Go trusts the MCLE certificate through SSL_CERT_FILE (Linux only).
	credential := must(azidentity.NewClientSecretCredential(
		os.Getenv("AZURE_TENANT_ID"), os.Getenv("AZURE_CLIENT_ID"), os.Getenv("AZURE_CLIENT_SECRET"),
		&azidentity.ClientSecretCredentialOptions{
			ClientOptions:            policy.ClientOptions{Cloud: config},
			DisableInstanceDiscovery: true,
		}))
	options := &arm.ClientOptions{ClientOptions: policy.ClientOptions{Cloud: config}, DisableRPRegistration: true}
	subscription := os.Getenv("AZURE_SUBSCRIPTION_ID")
	accounts := must(armstorage.NewAccountsClient(subscription, credential, options))
	containers := must(armstorage.NewBlobContainersClient(subscription, credential, options))
	web := must(armappservice.NewWebAppsClient(subscription, credential, options))

	creating := must(accounts.BeginCreate(ctx, group, account, armstorage.AccountCreateParameters{
		Location: to.Ptr("eastus"), Kind: to.Ptr(armstorage.KindStorageV2),
		SKU: &armstorage.SKU{Name: to.Ptr(armstorage.SKUNameStandardLRS)},
	}, nil))
	must(creating.PollUntilDone(ctx, nil))
	key := *must(accounts.ListKeys(ctx, group, account, nil)).Keys[0].Value
	must(containers.Create(ctx, group, account, "results", armstorage.BlobContainer{}, nil))

	// The data-plane clients keep Azure's host names; MCLE is their HTTP proxy.
	proxy := must(url.Parse(os.Getenv("MCLE_ENDPOINT")))
	through := &http.Client{Transport: &http.Transport{Proxy: http.ProxyURL(proxy)}}
	transport := policy.ClientOptions{Transport: through}
	queueKey := must(azqueue.NewSharedKeyCredential(account, key))
	blobKey := must(azblob.NewSharedKeyCredential(account, key))
	queues := must(azqueue.NewServiceClientWithSharedKeyCredential(
		"http://"+account+".queue.core.windows.net", queueKey, &azqueue.ClientOptions{ClientOptions: transport}))
	blobs := must(azblob.NewClientWithSharedKeyCredential(
		"http://"+account+".blob.core.windows.net", blobKey, &azblob.ClientOptions{ClientOptions: transport}))
	queue := queues.NewQueueClient("jobs")
	must(queue.Create(ctx, nil))

	site := must(web.BeginCreateOrUpdate(ctx, group, app, armappservice.Site{
		Location: to.Ptr("eastus"), Kind: to.Ptr("functionapp,linux"),
	}, nil))
	must(site.PollUntilDone(ctx, nil))
	must(web.UpdateApplicationSettings(ctx, group, app, armappservice.StringDictionary{
		Properties: map[string]*string{"FUNCTIONS_WORKER_RUNTIME": to.Ptr("node")},
	}, nil))
	post(through, "http://"+app+".scm.azurewebsites.net/api/zipdeploy", "application/zip", zipped(map[string]string{
		"host.json":           `{"version": "2.0"}`,
		"shout/function.json": bindings,
		"shout/index.js":      function,
	}))

	must(queue.EnqueueMessage(ctx, "hello", nil))
	for _, message := range must(queue.DequeueMessage(ctx, nil)).Messages {
		body := must(json.Marshal(map[string]string{"text": *message.MessageText}))
		var reply struct{ Result string }
		check(json.Unmarshal(post(through, "http://"+app+".azurewebsites.net/api/shout", "application/json", body), &reply))
		must(blobs.UploadBuffer(ctx, "results", "result.txt", []byte(reply.Result), nil))
		must(queue.DeleteMessage(ctx, *message.MessageID, *message.PopReceipt, nil))
	}

	download := must(blobs.DownloadStream(ctx, "results", "result.txt", nil))
	defer download.Body.Close()
	if result := string(must(io.ReadAll(download.Body))); result != "HELLO" {
		log.Fatalf("unexpected result %q", result)
	}
	fmt.Println("azure/go: OK")
}

func post(client *http.Client, target, contentType string, body []byte) []byte {
	response := must(client.Post(target, contentType, bytes.NewReader(body)))
	defer response.Body.Close()
	reply := must(io.ReadAll(response.Body))
	if response.StatusCode >= 300 {
		log.Fatalf("POST %s: %s %s", target, response.Status, reply)
	}
	return reply
}

func zipped(files map[string]string) []byte {
	var buffer bytes.Buffer
	archive := zip.NewWriter(&buffer)
	for name, source := range files {
		file := must(archive.Create(name))
		must(file.Write([]byte(source)))
	}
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
