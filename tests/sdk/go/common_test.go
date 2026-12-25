// Shared setup. Each test is run on its own by the pytest wrapper, which starts the emulator
// and passes its address in MCLE_URL.
package ibm

import (
	"bytes"
	"encoding/json"
	"io"
	"net/http"
	"net/url"
	"os"
	"strings"
	"testing"

	"github.com/IBM/go-sdk-core/v5/core"
)

const account = "6d636c65000000000000000000000000"

func base(t *testing.T) string {
	u := os.Getenv("MCLE_URL")
	if u == "" {
		t.Fatal("MCLE_URL is not set; run these through tests/sdk/test_ibm_go_clients.py")
	}
	return u
}

// call sends a request outside the SDK under test, for setup.
func call(t *testing.T, method, path, token, host string, body any, headers ...[2]string) map[string]any {
	t.Helper()
	var data io.Reader
	if raw, ok := body.([]byte); ok {
		data = bytes.NewReader(raw)
	} else if body != nil {
		b, err := json.Marshal(body)
		if err != nil {
			t.Fatal(err)
		}
		data = bytes.NewReader(b)
	}
	req, err := http.NewRequest(method, base(t)+path, data)
	if err != nil {
		t.Fatal(err)
	}
	req.Header.Set("Authorization", "Bearer "+token)
	req.Header.Set("Content-Type", "application/json")
	if host != "" {
		req.Host = host
	}
	for _, h := range headers {
		req.Header.Set(h[0], h[1])
	}
	res, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	defer res.Body.Close()
	out, _ := io.ReadAll(res.Body)
	if res.StatusCode >= 300 {
		t.Fatalf("%s %s: %d %s", method, path, res.StatusCode, out)
	}
	m := map[string]any{}
	_ = json.Unmarshal(out, &m)
	return m
}

func token(t *testing.T, apikey string) string {
	t.Helper()
	res, err := http.PostForm(base(t)+"/identity/token", url.Values{
		"grant_type": {"urn:ibm:params:oauth:grant-type:apikey"}, "apikey": {apikey}})
	if err != nil {
		t.Fatal(err)
	}
	defer res.Body.Close()
	var out struct {
		AccessToken string `json:"access_token"`
	}
	if err := json.NewDecoder(res.Body).Decode(&out); err != nil || out.AccessToken == "" {
		t.Fatalf("no token: %v", err)
	}
	return out.AccessToken
}

func bearer(tok string) core.Authenticator {
	return &core.BearerTokenAuthenticator{BearerToken: tok}
}

// instance creates a resource instance and returns it.
func instance(t *testing.T, admin, name, plan string, extra map[string]any) map[string]any {
	t.Helper()
	body := map[string]any{"name": name, "target": "us-south", "resource_group": "rg1", "resource_plan_id": plan}
	for k, v := range extra {
		body[k] = v
	}
	return call(t, "POST", "/v2/resource_instances", admin, "", body)
}

// restricted is a service ID that holds only the policies the test gives it.
type restricted struct {
	id, token string
}

func newRestricted(t *testing.T, admin string) restricted {
	t.Helper()
	sid := call(t, "POST", "/v1/serviceids/", admin, "", map[string]any{"account_id": account, "name": "probe"})
	me := sid["iam_id"].(string)
	key := call(t, "POST", "/v1/apikeys", admin, "", map[string]any{"name": "probe", "iam_id": me, "account_id": account})
	return restricted{me, token(t, key["apikey"].(string))}
}

func attributes(pairs map[string]string) []map[string]string {
	out := []map[string]string{{"name": "accountId", "value": account}}
	for k, v := range pairs {
		out = append(out, map[string]string{"name": k, "value": v})
	}
	return out
}

func allow(t *testing.T, admin string, who restricted, role string, on map[string]string) {
	t.Helper()
	iamMode(t, "audit")
	defer iamMode(t, "enforce")
	call(t, "POST", "/v1/policies", admin, "iam.cloud.ibm.com", map[string]any{
		"type":      "access",
		"subjects":  []any{map[string]any{"attributes": []any{map[string]string{"name": "iam_id", "value": who.id}}}},
		"roles":     []any{map[string]string{"role_id": "crn:v1:bluemix:public:iam::::role:" + role}},
		"resources": []any{map[string]any{"attributes": attributes(on)}},
	})
}

// iamMode switches between enforcing policies and only auditing them. Setup runs under audit,
// because once any policy exists the admin token is held to them too.
func iamMode(t *testing.T, mode string) {
	t.Helper()
	call(t, "POST", "/_mcle/iam/mode", "", "", map[string]string{"mode": mode})
}

// denyOutside adds a context-based restriction, IBM's explicit deny, that admits only an
// address the test is not calling from.
func denyOutside(t *testing.T, admin string, on map[string]string) {
	t.Helper()
	iamMode(t, "audit")
	defer iamMode(t, "enforce")
	zone := call(t, "POST", "/v1/zones", admin, "", map[string]any{
		"name": "office", "account_id": account,
		"addresses": []any{map[string]string{"type": "ipAddress", "value": "203.0.113.10"}}})
	call(t, "POST", "/v1/rules", admin, "", map[string]any{
		"contexts": []any{map[string]any{"attributes": []any{
			map[string]string{"name": "networkZoneId", "value": zone["id"].(string)}}}},
		"resources":        []any{map[string]any{"attributes": attributes(on)}},
		"enforcement_mode": "enabled"})
}

// status is the HTTP status of an SDK call, which fails the test if no response came.
func status(t *testing.T, res *core.DetailedResponse, err error) int {
	t.Helper()
	if res == nil {
		t.Fatalf("no response: %v", err)
	}
	return res.StatusCode
}

func want(t *testing.T, code int, res *core.DetailedResponse, err error) {
	t.Helper()
	if got := status(t, res, err); got != code {
		t.Fatalf("status %d, want %d: %v %v", got, code, err, res.Result)
	}
	if code >= 300 && (err == nil || strings.TrimSpace(err.Error()) == "") {
		t.Fatalf("status %d carried no error message", code)
	}
}

func ok(t *testing.T, res *core.DetailedResponse, err error) {
	t.Helper()
	if err != nil {
		t.Fatalf("%v (%v)", err, res)
	}
}
