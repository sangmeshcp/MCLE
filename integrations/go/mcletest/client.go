package mcletest

import (
	"context"
	"encoding/json"
	"fmt"
	"net/url"
	"os"
	"sort"
	"strconv"
	"strings"
	"testing"
	"time"
)

// Client reads and controls an instance on behalf of one test. Its methods fail that test
// when the emulator cannot be reached.
type Client struct {
	t    testing.TB
	inst *Instance

	// Sandboxes read and judged; "" means the whole instance.
	scopes        []string
	id            string
	accessKey     string
	env           map[string]string
	defaultBefore map[string]bool
	baseline      map[string]bool
	seen          map[string]entry
	faultsBefore  json.RawMessage
}

// Client covers every call of an instance this run owns, and the default sandbox of a shared
// one.
func (i *Instance) Client(t testing.TB) *Client {
	c := &Client{t: t, inst: i, scopes: []string{""}, seen: map[string]entry{}}
	if !i.owned {
		c.scopes = []string{defaultSandbox}
	}
	t.Cleanup(c.restoreFaults)
	return c
}

// Sandbox creates an isolated sandbox, deleted when the test ends.
//
// AWS clients using its access key land in it. Other clouds' clients must send Headers; on an
// instance this run owns, their calls in the default sandbox made from now on are read and
// judged too. With t.Parallel that includes other tests' calls: use Start instead.
func (i *Instance) Sandbox(t testing.TB) *Client {
	t.Helper()
	c := &Client{t: t, inst: i, seen: map[string]entry{}}
	var made struct {
		ID        string            `json:"id"`
		AccessKey string            `json:"access_key"`
		Env       map[string]string `json:"env"`
	}
	c.call("POST", "sandboxes", nil, "", map[string]any{}, &made)
	c.id, c.accessKey, c.env = made.ID, made.AccessKey, made.Env
	c.scopes = []string{c.id}
	c.defaultBefore = map[string]bool{}
	for _, e := range c.entries(defaultSandbox) {
		c.defaultBefore[e.RequestID] = true
	}
	if i.owned {
		c.scopes = append(c.scopes, defaultSandbox)
		c.baseline = c.defaultBefore
	}
	t.Cleanup(func() {
		c.restoreFaults()
		c.call("DELETE", "sandboxes/"+c.id, nil, "", nil, nil)
	})
	return c
}

func (c *Client) call(method, path string, query url.Values, sandbox string, body, out any) {
	c.t.Helper()
	// Not t.Context: cleanups run after the test's context ends.
	if err := c.inst.call(context.Background(), method, path, query, sandbox, body, out); err != nil {
		c.t.Fatalf("mcletest: %v", err)
	}
}

// URL is the instance's endpoint.
func (c *Client) URL() string { return c.inst.url }

// CAPath is the CA certificate of an instance this run started, for HTTPS clients.
func (c *Client) CAPath() string { return c.inst.caPath }

// SandboxID is empty for a client of the whole instance.
func (c *Client) SandboxID() string { return c.id }

// AccessKey is the AWS access key that routes to the sandbox, or "test".
func (c *Client) AccessKey() string {
	if c.accessKey == "" {
		return "test"
	}
	return c.accessKey
}

// Headers route a request of any cloud to the sandbox.
func (c *Client) Headers() map[string]string {
	if c.id == "" {
		return map[string]string{}
	}
	return map[string]string{sandboxHeader: c.id}
}

// Env returns the client variables that point SDKs at this client's instance or sandbox.
func (c *Client) Env() map[string]string {
	c.t.Helper()
	env := map[string]string{}
	if c.env == nil {
		c.call("GET", "env", nil, "", nil, &env)
	} else {
		for k, v := range c.env {
			env[k] = v
		}
	}
	for k, v := range c.inst.wire {
		env[k] = v
	}
	return env
}

// Setenv applies Env for the duration of the test and clears settings that would override it.
// Like t.Setenv it cannot be used in parallel tests.
func (c *Client) Setenv() {
	c.t.Helper()
	for _, pair := range os.Environ() {
		name, _, _ := strings.Cut(pair, "=")
		switch {
		case strings.HasPrefix(name, "AWS_ENDPOINT_URL_"), name == "AWS_PROFILE",
			name == "AWS_DEFAULT_PROFILE", name == "AWS_SESSION_TOKEN",
			name == "AWS_SECURITY_TOKEN", name == "AWS_IGNORE_CONFIGURED_ENDPOINT_URLS":
			c.t.Setenv(name, "")
			os.Unsetenv(name)
		}
	}
	for k, v := range c.Env() {
		c.t.Setenv(k, v)
	}
	for _, name := range []string{"NO_PROXY", "no_proxy"} {
		c.t.Setenv(name, strings.TrimPrefix(os.Getenv(name)+",localhost,127.0.0.1", ","))
	}
}

// Filter narrows Messages, Invocations and Requests. Zero fields are not filtered on.
type Filter struct {
	Cloud, Service string
	// Name is the queue, stream or function (Messages and Invocations).
	Name string
	// Op is the operation (Requests).
	Op    string
	Limit int
}

func (f Filter) query() url.Values {
	q := url.Values{}
	for k, v := range map[string]string{"cloud": f.Cloud, "service": f.Service, "name": f.Name, "op": f.Op} {
		if v != "" {
			q.Set(k, v)
		}
	}
	if f.Limit > 0 {
		q.Set("limit", strconv.Itoa(f.Limit))
	}
	return q
}

// Message is a queued or streamed message.
type Message struct {
	Cloud        string         `json:"cloud"`
	Service      string         `json:"service"`
	Kind         string         `json:"kind"`
	Name         string         `json:"name"`
	ID           string         `json:"id"`
	Body         string         `json:"body"`
	BodyEncoding string         `json:"body_encoding"`
	Attributes   map[string]any `json:"attributes"`
	State        string         `json:"state"`
}

// Invocation is a function call.
type Invocation struct {
	Name      string `json:"name"`
	Function  string `json:"function"`
	RequestID string `json:"request_id"`
	Payload   any    `json:"payload"`
	Result    any    `json:"result"`
	Error     any    `json:"error"`
	Logs      string `json:"logs"`
}

// Request is a handled API call.
type Request struct {
	Time      string `json:"time"`
	RequestID string `json:"request_id"`
	Cloud     string `json:"cloud"`
	Service   string `json:"service"`
	Op        string `json:"op"`
	Level     string `json:"level"`
	Status    int    `json:"status"`
	Outcome   string `json:"outcome"`
	Resource  string `json:"resource"`
}

func rows[T any](c *Client, path string, q url.Values) []T {
	c.t.Helper()
	all := []T{}
	for _, scope := range c.scopes {
		var page []T
		c.call("GET", path, q, scope, nil, &page)
		all = append(all, page...)
	}
	return all
}

// Messages reads queue and stream contents without consuming them.
func (c *Client) Messages(f Filter) []Message {
	c.t.Helper()
	return rows[Message](c, "messages", f.query())
}

// Invocations lists function calls.
func (c *Client) Invocations(f Filter) []Invocation {
	c.t.Helper()
	return rows[Invocation](c, "invocations", f.query())
}

// Mailbox lists the email and SMS the emulator accepted and did not deliver, oldest first.
func (c *Client) Mailbox() []map[string]any {
	c.t.Helper()
	return rows[map[string]any](c, "mailbox", nil)
}

// Requests lists recent API calls, oldest first.
func (c *Client) Requests(f Filter) []Request {
	c.t.Helper()
	all := rows[Request](c, "requests", f.query())
	sort.SliceStable(all, func(a, b int) bool { return all[a].Time < all[b].Time })
	return all
}

// Reset deletes resources and recorded calls. Calls made so far are still judged.
func (c *Client) Reset() {
	c.t.Helper()
	c.collect()
	for _, scope := range c.scopes {
		c.call("POST", "reset", nil, scope, nil, nil)
	}
	c.baseline = nil
}

// AdvanceClock moves the emulator's clock forward, for the whole instance and for good. The
// instance needs `--clock fixed:<time>`.
func (c *Client) AdvanceClock(d time.Duration) {
	c.t.Helper()
	advance := func(d time.Duration) int64 {
		c.t.Helper()
		var out struct {
			Now int64 `json:"now"`
		}
		c.call("POST", "clock/advance", nil, "", map[string]any{"ms": d.Milliseconds()}, &out)
		return out.Now
	}
	before := advance(0)
	// The real clock ignores the request without saying so. Times are whole seconds, so very
	// short advances cannot be checked.
	if moved := advance(d) - before; d >= 2*time.Second && moved < int64(d/time.Second)-1 {
		c.t.Fatalf("mcletest: the clock did not move: start the instance with --clock fixed:<RFC 3339 time>")
	}
}

// Fault is a fault rule, as in `--faults`. Empty selectors match everything.
type Fault struct {
	Cloud     string      `json:"cloud,omitempty"`
	Service   string      `json:"service,omitempty"`
	Op        string      `json:"op,omitempty"`
	Resource  string      `json:"resource,omitempty"`
	Principal string      `json:"principal,omitempty"`
	Error     *FaultError `json:"error,omitempty"`
	LatencyMS int         `json:"latency_ms,omitempty"`
	Times     int         `json:"times,omitempty"`
}

// FaultError is the error a matching call fails with.
type FaultError struct {
	Code    string `json:"code"`
	Status  int    `json:"status,omitempty"`
	Message string `json:"message,omitempty"`
}

func (c *Client) rememberFaults() {
	c.t.Helper()
	if c.faultsBefore == nil {
		c.call("GET", "faults", nil, "", nil, &c.faultsBefore)
	}
}

// AddFaults adds rules to the whole instance. They are removed when the test ends.
func (c *Client) AddFaults(faults ...Fault) {
	c.t.Helper()
	c.rememberFaults()
	c.call("POST", "faults", nil, "", faults, nil)
}

// Faults lists the instance's rules.
func (c *Client) Faults() []Fault {
	c.t.Helper()
	var all []Fault
	c.call("GET", "faults", nil, "", nil, &all)
	return all
}

// ClearFaults removes all rules until the test ends.
func (c *Client) ClearFaults() {
	c.t.Helper()
	c.rememberFaults()
	c.call("DELETE", "faults", nil, "", nil, nil)
}

func (c *Client) restoreFaults() {
	if c.faultsBefore != nil {
		c.call("PUT", "faults", nil, "", c.faultsBefore, nil)
		c.faultsBefore = nil
	}
}

// Level is the fidelity AssertNoGaps requires.
type Level string

const (
	// L1 requires that every operation exists.
	L1 Level = "L1"
	// L2 also requires data operations to behave, not only store what they are given.
	L2 Level = "L2"
)

type entry struct {
	RequestID string `json:"request_id"`
	Cloud     string `json:"cloud"`
	Service   string `json:"service"`
	Op        string `json:"op"`
	Level     string `json:"level"`
	Plane     string `json:"plane"`
	Status    int    `json:"status"`
}

func (e entry) isGap(level Level) bool {
	// MCLE records unknown services and refused options as L0.
	return e.Level == "L0" ||
		(level == L2 && e.Level == "L1" && e.Plane == "Data")
}

// Gap is an operation the emulator did not emulate.
type Gap struct {
	Cloud, Service, Op, Level string
	Status, Calls             int
}

func (g Gap) String() string {
	why := "stored only (L1)"
	if g.Level == "L0" {
		why = "not implemented"
	}
	return fmt.Sprintf("%s/%s/%s: %s, %d call(s)", g.Cloud, g.Service, g.Op, why, g.Calls)
}

func group(entries []entry, level Level) []Gap {
	counts := map[Gap]int{}
	for _, e := range entries {
		if e.isGap(level) {
			counts[Gap{Cloud: e.Cloud, Service: e.Service, Op: e.Op, Level: e.Level, Status: e.Status}]++
		}
	}
	gaps := make([]Gap, 0, len(counts))
	for g, n := range counts {
		g.Calls = n
		gaps = append(gaps, g)
	}
	sort.Slice(gaps, func(a, b int) bool { return gaps[a].String() < gaps[b].String() })
	return gaps
}

func (c *Client) entries(scope string) []entry {
	c.t.Helper()
	var report struct {
		Entries []entry `json:"entries"`
	}
	c.call("GET", "report", url.Values{"format": {"json"}}, scope, nil, &report)
	return report.Entries
}

func (c *Client) collect() {
	c.t.Helper()
	for _, scope := range c.scopes {
		for _, e := range c.entries(scope) {
			if !c.baseline[e.RequestID] {
				c.seen[e.RequestID] = e
			}
		}
	}
}

// Gaps lists the judged calls that were not emulated at level.
func (c *Client) Gaps(level Level) []Gap {
	c.t.Helper()
	if level != L1 && level != L2 {
		c.t.Fatalf("mcletest: level must be L1 or L2, not %q", level)
	}
	c.collect()
	all := make([]entry, 0, len(c.seen))
	for _, e := range c.seen {
		all = append(all, e)
	}
	return group(all, level)
}

// AssertOption adjusts AssertNoGaps.
type AssertOption func(*assertOptions)

type assertOptions struct{ allowNoCalls bool }

// AllowNoCalls lets AssertNoGaps pass when nothing was recorded.
func AllowNoCalls() AssertOption { return func(o *assertOptions) { o.allowNoCalls = true } }

// AssertNoGaps fails the test, naming the operations, if a judged call was not emulated at
// level. It also fails when no call was recorded, which usually means the code under test is
// not talking to this instance or sandbox.
func (c *Client) AssertNoGaps(level Level, opts ...AssertOption) {
	c.t.Helper()
	o := assertOptions{}
	for _, opt := range opts {
		opt(&o)
	}
	gaps := c.Gaps(level)
	if c.id != "" && !c.inst.owned {
		var stray []entry
		for _, e := range c.entries(defaultSandbox) {
			if !c.defaultBefore[e.RequestID] {
				stray = append(stray, e)
			}
		}
		if s := group(stray, level); len(s) > 0 {
			c.t.Logf("mcletest: gaps in the shared default sandbox, which may or may not be this test's: %v", s)
		}
	}
	if len(gaps) > 0 {
		lines := make([]string, len(gaps))
		for i, g := range gaps {
			lines[i] = "  " + g.String()
		}
		c.t.Errorf("MCLE did not emulate %d operation(s) at %s:\n%s", len(gaps), level,
			strings.Join(lines, "\n"))
		return
	}
	if len(c.seen) == 0 && !o.allowNoCalls {
		c.t.Errorf("MCLE recorded no calls here, so there is nothing to judge. Check that the code "+
			"under test uses this instance (and, for a sandbox, its access key or the %s header), "+
			"or pass mcletest.AllowNoCalls().", sandboxHeader)
	}
}
