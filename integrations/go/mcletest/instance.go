// Package mcletest runs the MCLE emulator for Go tests and asserts on what it received.
package mcletest

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
	"time"
)

const (
	defaultSandbox = "default"
	sandboxHeader  = "x-mcle-sandbox"
)

// Management calls never go through an HTTP proxy from the environment.
var httpClient = &http.Client{Timeout: 30 * time.Second, Transport: &http.Transport{Proxy: nil}}

type options struct {
	binary string
	args   []string
}

// Option configures an instance that New or Start runs. It has no effect on a shared one.
type Option func(*options)

// WithBinary sets the mcle binary, overriding MCLE_BIN and PATH.
func WithBinary(path string) Option { return func(o *options) { o.binary = path } }

// WithArgs adds `mcle start` flags, such as "--iam", "enforce".
func WithArgs(args ...string) Option {
	return func(o *options) { o.args = append(o.args, args...) }
}

// Instance is one MCLE server, started by this process or shared.
type Instance struct {
	url    string
	owned  bool
	caPath string
	wire   map[string]string

	cmd  *exec.Cmd
	done chan struct{}
	dir  string
}

// New attaches to MCLE_ENDPOINT if set, and otherwise runs `mcle start` on free ports.
// Call Close when done, for example at the end of TestMain.
func New(ctx context.Context, opts ...Option) (*Instance, error) {
	if endpoint := os.Getenv("MCLE_ENDPOINT"); endpoint != "" {
		return Connect(ctx, endpoint, false)
	}
	o := options{}
	for _, opt := range opts {
		opt(&o)
	}
	return start(ctx, o)
}

// Connect uses a server that is already running. owned says that only this test run sends it
// requests, which lets the assertions judge every call rather than one sandbox.
func Connect(ctx context.Context, endpoint string, owned bool) (*Instance, error) {
	i := &Instance{url: strings.TrimRight(endpoint, "/"), owned: owned}
	if err := i.call(ctx, "GET", "ready", nil, "", nil, nil); err != nil {
		return nil, err
	}
	return i, nil
}

func start(ctx context.Context, o options) (*Instance, error) {
	binary := o.binary
	if binary == "" {
		binary = os.Getenv("MCLE_BIN")
	}
	if binary == "" {
		found, err := exec.LookPath("mcle")
		if err != nil {
			return nil, errors.New("no mcle binary: set MCLE_BIN, put mcle on PATH, or set MCLE_ENDPOINT")
		}
		binary = found
	}
	dir, err := os.MkdirTemp("", "mcle-test-")
	if err != nil {
		return nil, err
	}
	portFile := filepath.Join(dir, "ports.json")
	// A private CA, so parallel instances do not race to create the shared one.
	caDir := os.Getenv("MCLE_CA_DIR")
	if caDir == "" {
		caDir = filepath.Join(dir, "ca")
	}
	args := []string{"start", "--port", "0", "--port-file", portFile, "--ca-dir", caDir}
	for _, wire := range []string{"kafka", "amqp", "registry", "dns"} {
		args = append(args, "--"+wire+"-port", "0")
	}
	logFile, err := os.Create(filepath.Join(dir, "mcle.log"))
	if err != nil {
		os.RemoveAll(dir)
		return nil, err
	}
	defer logFile.Close()
	cmd := exec.Command(binary, append(args, o.args...)...)
	cmd.Stdout, cmd.Stderr = logFile, logFile
	if err := cmd.Start(); err != nil {
		os.RemoveAll(dir)
		return nil, err
	}
	i := &Instance{owned: true, cmd: cmd, done: make(chan struct{}), dir: dir,
		caPath: filepath.Join(caDir, "ca.pem")}
	go func() {
		_ = cmd.Wait()
		close(i.done)
	}()

	ctx, cancel := context.WithTimeout(ctx, 30*time.Second)
	defer cancel()
	for {
		if i.ready(ctx, portFile) {
			return i, nil
		}
		var why string
		select {
		case <-i.done:
			why = "mcle exited"
		case <-ctx.Done():
			why = "mcle was not ready: " + ctx.Err().Error()
		case <-time.After(20 * time.Millisecond):
			continue
		}
		log, _ := os.ReadFile(logFile.Name())
		_ = i.Close()
		if len(log) > 2000 {
			log = log[len(log)-2000:]
		}
		return nil, fmt.Errorf("%s\n%s", why, log)
	}
}

func (i *Instance) ready(ctx context.Context, portFile string) bool {
	raw, err := os.ReadFile(portFile)
	if err != nil {
		return false
	}
	var ports map[string]any
	if json.Unmarshal(raw, &ports) != nil {
		return false
	}
	port := func(name string) (string, bool) {
		n, ok := ports[name].(float64)
		return strconv.Itoa(int(n)), ok
	}
	httpPort, ok := port("http")
	if !ok {
		return false
	}
	i.url = "http://127.0.0.1:" + httpPort
	i.wire = map[string]string{}
	for key, v := range map[string][2]string{
		"kafka": {"MCLE_KAFKA_BOOTSTRAP", ""}, "amqp": {"MCLE_AMQP_ENDPOINT", "amqp://"},
		"registry": {"MCLE_REGISTRY", ""}, "dns": {"MCLE_DNS", ""},
	} {
		if p, ok := port(key); ok {
			i.wire[v[0]] = v[1] + "127.0.0.1:" + p
		}
	}
	return i.call(ctx, "GET", "ready", nil, "", nil, nil) == nil
}

// URL is the instance's endpoint.
func (i *Instance) URL() string { return i.url }

// Close stops a server this instance started. It leaves a shared one running.
func (i *Instance) Close() error {
	if i.cmd == nil {
		return nil
	}
	if i.cmd.Process.Signal(os.Interrupt) != nil {
		_ = i.cmd.Process.Kill()
	}
	select {
	case <-i.done:
	case <-time.After(10 * time.Second):
		_ = i.cmd.Process.Kill()
		<-i.done
	}
	i.cmd = nil
	return os.RemoveAll(i.dir)
}

func (i *Instance) call(ctx context.Context, method, path string, query url.Values,
	sandbox string, body, out any) error {
	u := i.url + "/_mcle/" + path
	if len(query) > 0 {
		u += "?" + query.Encode()
	}
	var reader io.Reader
	if body != nil {
		raw, err := json.Marshal(body)
		if err != nil {
			return err
		}
		reader = bytes.NewReader(raw)
	}
	req, err := http.NewRequestWithContext(ctx, method, u, reader)
	if err != nil {
		return err
	}
	req.Header.Set("content-type", "application/json")
	if sandbox != "" {
		req.Header.Set(sandboxHeader, sandbox)
	}
	res, err := httpClient.Do(req)
	if err != nil {
		return err
	}
	defer res.Body.Close()
	raw, err := io.ReadAll(res.Body)
	if err != nil {
		return err
	}
	if res.StatusCode >= 300 {
		return fmt.Errorf("%s /_mcle/%s: HTTP %d: %s", method, path, res.StatusCode,
			strings.TrimSpace(string(raw)))
	}
	if out == nil {
		return nil
	}
	return json.Unmarshal(raw, out)
}

// Start gives one test an isolated emulator, cleaned up when the test ends: its own process,
// or a sandbox when MCLE_ENDPOINT points at a shared one.
func Start(t testing.TB, opts ...Option) *Client {
	t.Helper()
	i, err := New(context.Background(), opts...)
	if err != nil {
		t.Fatalf("mcletest: %v", err)
	}
	t.Cleanup(func() { _ = i.Close() })
	if i.owned {
		return i.Client(t)
	}
	return i.Sandbox(t)
}
