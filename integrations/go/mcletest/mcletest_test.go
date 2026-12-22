package mcletest

import (
	"context"
	"fmt"
	"io"
	"net/http"
	"os"
	"strings"
	"testing"
	"time"
)

// Set MCLE_BIN to a built binary (or put mcle on PATH) to run these.

// aws sends an AWS JSON protocol request with the client's access key.
func aws(t testing.TB, c *Client, service, target, body string) (int, string) {
	t.Helper()
	return send(t, "POST", c.URL()+"/", body, map[string]string{
		"authorization": "AWS4-HMAC-SHA256 Credential=" + c.AccessKey() +
			"/20300101/us-east-1/" + service + "/aws4_request, SignedHeaders=host, Signature=0",
		"content-type": "application/x-amz-json-1.0",
		"x-amz-target": target,
	})
}

func send(t testing.TB, method, url, body string, headers map[string]string) (int, string) {
	t.Helper()
	req, err := http.NewRequest(method, url, strings.NewReader(body))
	if err != nil {
		t.Fatal(err)
	}
	for k, v := range headers {
		req.Header.Set(k, v)
	}
	res, err := httpClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	defer res.Body.Close()
	out, err := io.ReadAll(res.Body)
	if err != nil {
		t.Fatal(err)
	}
	return res.StatusCode, string(out)
}

func createQueue(t testing.TB, c *Client, name string) string {
	t.Helper()
	status, body := aws(t, c, "sqs", "AmazonSQS.CreateQueue", `{"QueueName":"`+name+`"}`)
	if status != 200 {
		t.Fatalf("CreateQueue: %d %s", status, body)
	}
	return c.URL() + "/000000000000/" + name
}

func listQueues(t testing.TB, c *Client) string {
	t.Helper()
	_, body := aws(t, c, "sqs", "AmazonSQS.ListQueues", `{}`)
	return body
}

func unemulated(t testing.TB, c *Client) {
	t.Helper()
	status, body := aws(t, c, "cognito-idp", "AWSCognitoIdentityProviderService.ListUserPools", `{}`)
	if status != 501 {
		t.Fatalf("expected 501, got %d %s", status, body)
	}
}

// recorder collects what an assertion reports instead of failing the real test.
type recorder struct {
	testing.TB
	errors, logs []string
}

func (r *recorder) Helper() {}
func (r *recorder) Errorf(format string, args ...any) {
	r.errors = append(r.errors, fmt.Sprintf(format, args...))
}
func (r *recorder) Logf(format string, args ...any) {
	r.logs = append(r.logs, fmt.Sprintf(format, args...))
}

func TestStartMessagesAndRequests(t *testing.T) {
	t.Setenv("MCLE_ENDPOINT", "")
	c := Start(t)
	queue := createQueue(t, c, "jobs")
	aws(t, c, "sqs", "AmazonSQS.SendMessage", `{"QueueUrl":"`+queue+`","MessageBody":"hello"}`)

	got := c.Messages(Filter{Service: "sqs", Name: "jobs"})
	if len(got) != 1 || got[0].Body != "hello" {
		t.Fatalf("messages: %+v", got)
	}
	if reqs := c.Requests(Filter{Op: "SendMessage"}); len(reqs) != 1 || reqs[0].Level != "L2" {
		t.Fatalf("requests: %+v", reqs)
	}
	if n := len(c.Invocations(Filter{})) + len(c.Mailbox()); n != 0 {
		t.Fatalf("unexpected invocations or mail: %d", n)
	}
	c.AssertNoGaps(L2)
}

func TestMailboxShowsSentMail(t *testing.T) {
	t.Setenv("MCLE_ENDPOINT", "")
	c := Start(t)
	form := func(body string) {
		status, out := send(t, "POST", c.URL()+"/", body, map[string]string{
			"authorization": "AWS4-HMAC-SHA256 Credential=" + c.AccessKey() +
				"/20300101/us-east-1/ses/aws4_request, SignedHeaders=host, Signature=0",
			"content-type": "application/x-www-form-urlencoded",
		})
		if status != 200 {
			t.Fatalf("%s: %d %s", body, status, out)
		}
	}
	form("Action=VerifyEmailIdentity&EmailAddress=app%40example.com")
	form("Action=SendEmail&Source=app%40example.com&Destination.ToAddresses.member.1=a%40example.net" +
		"&Message.Subject.Data=Reset&Message.Body.Text.Data=link")
	mail := c.Mailbox()
	if len(mail) != 1 || mail[0]["subject"] != "Reset" || mail[0]["channel"] != "email" {
		t.Fatalf("mailbox: %+v", mail)
	}
}

func TestInstancesAreIsolatedInParallel(t *testing.T) {
	t.Setenv("MCLE_ENDPOINT", "")
	for _, name := range []string{"a", "b", "c"} {
		t.Run(name, func(t *testing.T) {
			t.Parallel()
			c := Start(t)
			if body := listQueues(t, c); strings.Contains(body, "000000000000") {
				t.Fatalf("not empty: %s", body)
			}
			createQueue(t, c, "same")
			c.AssertNoGaps(L2)
		})
	}
}

func TestAssertNoGaps(t *testing.T) {
	t.Setenv("MCLE_ENDPOINT", "")
	r := &recorder{TB: t}
	c := Start(t)
	c.t = r

	c.AssertNoGaps(L2)
	if len(r.errors) != 1 || !strings.Contains(r.errors[0], "recorded no calls") {
		t.Fatalf("empty: %q", r.errors)
	}
	c.AssertNoGaps(L2, AllowNoCalls())

	unemulated(t, c)
	c.Reset()
	r.errors = nil
	c.AssertNoGaps(L1)
	if len(r.errors) != 1 || !strings.Contains(r.errors[0], "aws/cognito-idp/") ||
		!strings.Contains(r.errors[0], "not implemented, 1 call") {
		t.Fatalf("gap: %q", r.errors)
	}
}

func TestStoredOnlyDataOperationsAreL2Gaps(t *testing.T) {
	stored := entry{Level: "L1", Plane: "Data"}
	if !stored.isGap(L2) || stored.isGap(L1) || (entry{Level: "L1", Plane: "Control"}).isGap(L2) {
		t.Fatal("wrong gap rule")
	}
}

func TestSandboxesOfOneInstance(t *testing.T) {
	t.Setenv("MCLE_ENDPOINT", "")
	inst, err := New(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	defer inst.Close()

	var first string
	t.Run("one", func(t *testing.T) {
		c := inst.Sandbox(t)
		first = c.SandboxID()
		createQueue(t, c, "same")
		unemulated(t, c)
		if gaps := c.Gaps(L2); len(gaps) != 1 {
			t.Fatalf("gaps: %v", gaps)
		}
		c.AddFaults(Fault{Service: "sqs", Error: &FaultError{Code: "Boom", Status: 500}})
		if status, _ := aws(t, c, "sqs", "AmazonSQS.ListQueues", `{}`); status != 500 {
			t.Fatalf("fault not applied: %d", status)
		}
	})
	t.Run("two", func(t *testing.T) {
		c := inst.Sandbox(t)
		if c.SandboxID() == first || len(c.Faults()) != 0 {
			t.Fatal("state from the earlier sandbox")
		}
		createQueue(t, c, "same")
		c.AssertNoGaps(L2)
		if c.Env()["AWS_ACCESS_KEY_ID"] != c.AccessKey() {
			t.Fatal("env does not name the sandbox")
		}
		// A client that cannot use the access key lands in the default sandbox.
		send(t, "GET", c.URL()+"/v1/nothing", "", map[string]string{"x-mcle-cloud": "gcp"})
		if gaps := c.Gaps(L2); len(gaps) != 1 || gaps[0].Cloud != "gcp" {
			t.Fatalf("default sandbox gaps: %v", gaps)
		}
	})
}

func TestSharedInstance(t *testing.T) {
	t.Setenv("MCLE_ENDPOINT", "")
	shared := Start(t)
	t.Setenv("MCLE_ENDPOINT", shared.URL())

	c := Start(t)
	if c.SandboxID() == "" {
		t.Fatal("a shared instance needs a sandbox")
	}
	r := &recorder{TB: t}
	c.t = r
	createQueue(t, c, "mine")
	send(t, "GET", c.URL()+"/v1/nothing", "", map[string]string{"x-mcle-cloud": "gcp"})
	c.AssertNoGaps(L2)
	c.t = t
	if len(r.errors) != 0 || len(r.logs) != 1 || !strings.Contains(r.logs[0], "shared default sandbox") {
		t.Fatalf("errors %q logs %q", r.errors, r.logs)
	}
}

func TestSetenvAndClock(t *testing.T) {
	t.Setenv("MCLE_ENDPOINT", "")
	t.Setenv("AWS_ENDPOINT_URL_SQS", "http://elsewhere.invalid")
	c := Start(t, WithArgs("--clock", "fixed:2030-01-01T00:00:00Z"))
	c.Setenv()
	if os.Getenv("AWS_ENDPOINT_URL") == "" || os.Getenv("AWS_ENDPOINT_URL_SQS") != "" ||
		os.Getenv("MCLE_KAFKA_BOOTSTRAP") == "" {
		t.Fatal("client variables not applied")
	}
	queue := createQueue(t, c, "later")
	aws(t, c, "sqs", "AmazonSQS.SendMessage",
		`{"QueueUrl":"`+queue+`","MessageBody":"x","DelaySeconds":900}`)
	receive := func() string {
		_, body := aws(t, c, "sqs", "AmazonSQS.ReceiveMessage", `{"QueueUrl":"`+queue+`"}`)
		return body
	}
	if strings.Contains(receive(), `"Body"`) {
		t.Fatal("delivered early")
	}
	c.AdvanceClock(16 * time.Minute)
	if !strings.Contains(receive(), `"Body"`) {
		t.Fatal("not delivered after advancing")
	}
}

func TestStartupFailureIsExplained(t *testing.T) {
	t.Setenv("MCLE_ENDPOINT", "")
	_, err := New(context.Background(), WithArgs("--iam", "bogus"))
	if err == nil || !strings.Contains(err.Error(), "bad --iam") {
		t.Fatalf("got %v", err)
	}
}
