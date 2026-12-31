// Package mcletf runs Terraform against MCLE from Go tests, with Terratest or without it.
//
// A Sandbox is one emulator of its own behind the HTTPS proxy of `mcle run --proxy`, so
// provider blocks stay as written. Its EnvVars and Terraform fields fit the EnvVars and
// TerraformBinary fields of Terratest's terraform.Options; this package does not import
// Terratest. It needs a POSIX shell, so it does not run on Windows.
package mcletf

import (
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/sangmeshcp/MCLE/integrations/go/mcletest"
)

const readyTimeout = 30 * time.Second

// Writes the environment the emulator gave this process, then lives until stdin closes.
const holder = `env -0 >"$1.tmp" && mv "$1.tmp" "$1" && exec cat >/dev/null`

type options struct {
	mcle      string
	terraform string
	args      []string
}

// Option configures a Sandbox.
type Option func(*options)

// WithBinary sets the mcle binary, overriding MCLE_BIN and PATH.
func WithBinary(path string) Option { return func(o *options) { o.mcle = path } }

// WithTerraform sets the Terraform or OpenTofu binary, overriding TERRAFORM and PATH.
func WithTerraform(path string) Option { return func(o *options) { o.terraform = path } }

// WithArgs adds `mcle run` flags, such as "--iam", "enforce" or "--strict=L2".
func WithArgs(args ...string) Option {
	return func(o *options) { o.args = append(o.args, args...) }
}

// Sandbox is one running emulator and what Terraform needs to reach it.
type Sandbox struct {
	// Terraform is the binary to run, for terraform.Options.TerraformBinary.
	Terraform string
	// EnvVars is for terraform.Options.EnvVars. Terraform must also inherit the environment
	// of the test process, which Terratest and os/exec do by default.
	EnvVars map[string]string

	mcle  string
	url   string
	dir   string
	log   string
	cmd   *exec.Cmd
	stdin io.Closer
	done  chan struct{}
	err   error
}

// Start runs a Sandbox for one test and stops it when the test ends. The test fails if the
// emulator exits with an error, for example on a --strict violation.
func Start(t testing.TB, opts ...Option) *Sandbox {
	t.Helper()
	s, err := New(context.Background(), opts...)
	if err != nil {
		t.Fatalf("mcletf: %v", err)
	}
	t.Cleanup(func() {
		if err := s.Close(); err != nil {
			t.Errorf("mcletf: %v", err)
		}
	})
	return s
}

func find(set, variable, name string) (string, error) {
	if set == "" {
		set = os.Getenv(variable)
	}
	if set == "" {
		set = name
	}
	path, err := exec.LookPath(set)
	if err != nil {
		return "", fmt.Errorf("no %s binary: set %s or put %s on PATH: %w", name, variable, name, err)
	}
	// Tests run Terraform in other directories.
	return filepath.Abs(path)
}

// New runs a Sandbox. Call Close when done.
func New(ctx context.Context, opts ...Option) (*Sandbox, error) {
	o := options{}
	for _, opt := range opts {
		opt(&o)
	}
	mcle, err := find(o.mcle, "MCLE_BIN", "mcle")
	if err != nil {
		return nil, err
	}
	terraform, err := find(o.terraform, "TERRAFORM", "terraform")
	if err != nil {
		return nil, err
	}
	dir, err := os.MkdirTemp("", "mcle-tf-test-")
	if err != nil {
		return nil, err
	}
	s := &Sandbox{Terraform: terraform, mcle: mcle, dir: dir,
		log: filepath.Join(dir, "mcle.log"), done: make(chan struct{})}
	if err := s.start(ctx, o.args); err != nil {
		os.RemoveAll(dir)
		return nil, err
	}
	return s, nil
}

func (s *Sandbox) start(ctx context.Context, extra []string) error {
	envFile := filepath.Join(s.dir, "env")
	args := []string{"run", "--proxy", "--port", "0"}
	for _, wire := range []string{"kafka", "amqp", "registry", "dns"} {
		args = append(args, "--"+wire+"-port", "0")
	}
	args = append(args, extra...)
	args = append(args, "--", "sh", "-c", holder, "sh", envFile)

	var given []string
	for _, pair := range os.Environ() {
		// These would make sandboxes share a port or state.
		switch name, _, _ := strings.Cut(pair, "="); name {
		case "MCLE_PORT", "MCLE_PORT_FILE", "MCLE_STATE_DIR":
		default:
			given = append(given, pair)
		}
	}
	logFile, err := os.Create(s.log)
	if err != nil {
		return err
	}
	defer logFile.Close()
	s.cmd = exec.Command(s.mcle, args...)
	s.cmd.Env = given
	s.cmd.Stdout, s.cmd.Stderr = logFile, logFile
	if s.stdin, err = s.cmd.StdinPipe(); err != nil {
		return err
	}
	if err := s.cmd.Start(); err != nil {
		return err
	}
	go func() {
		s.err = s.cmd.Wait()
		close(s.done)
	}()

	ctx, cancel := context.WithTimeout(ctx, readyTimeout)
	defer cancel()
	for {
		if raw, err := os.ReadFile(envFile); err == nil {
			s.url, s.EnvVars = envVars(given, strings.Split(string(raw), "\x00"))
			return nil
		}
		select {
		case <-s.done:
			return fmt.Errorf("mcle exited before it was ready\n%s", s.tail())
		case <-ctx.Done():
			_ = s.cmd.Process.Kill()
			<-s.done
			return fmt.Errorf("mcle was not ready: %w\n%s", ctx.Err(), s.tail())
		case <-time.After(20 * time.Millisecond):
		}
	}
}

// envVars returns the endpoint and what the command got beyond what mcle was given.
func envVars(given, got []string) (string, map[string]string) {
	before := map[string]string{}
	for _, pair := range given {
		name, value, _ := strings.Cut(pair, "=")
		before[name] = value
	}
	var url string
	added := map[string]string{}
	for _, pair := range got {
		name, value, ok := strings.Cut(pair, "=")
		if !ok {
			continue
		}
		if name == "MCLE_ENDPOINT" {
			url = value
		}
		switch name {
		case "PWD", "OLDPWD", "SHLVL", "_":
			continue
		}
		if old, had := before[name]; !had || old != value {
			added[name] = value
		}
	}
	// Terraform inherits these from the test process; empty means unset to the providers.
	for name := range before {
		if strings.HasPrefix(name, "AWS_ENDPOINT_URL") || name == "AWS_PROFILE" ||
			name == "AWS_DEFAULT_PROFILE" || name == "AWS_SESSION_TOKEN" ||
			name == "AWS_SECURITY_TOKEN" {
			added[name] = ""
		}
	}
	return url, added
}

func (s *Sandbox) tail() string {
	log, _ := os.ReadFile(s.log)
	if len(log) > 4000 {
		log = log[len(log)-4000:]
	}
	return string(log)
}

// URL is the emulator's own endpoint, for management calls and SDK endpoint overrides.
func (s *Sandbox) URL() string { return s.url }

// Client asserts on what the sandbox received, as mcletest does.
func (s *Sandbox) Client(t testing.TB) *mcletest.Client {
	t.Helper()
	i, err := mcletest.Connect(context.Background(), s.url, true)
	if err != nil {
		t.Fatalf("mcletf: %v", err)
	}
	return i.Client(t)
}

// Close stops the emulator and reports how it exited.
func (s *Sandbox) Close() error {
	if s.cmd == nil {
		return nil
	}
	_ = s.stdin.Close()
	var err error
	select {
	case <-s.done:
		if s.err != nil {
			err = fmt.Errorf("mcle: %w\n%s", s.err, s.tail())
		}
	case <-time.After(readyTimeout):
		_ = s.cmd.Process.Kill()
		<-s.done
		err = errors.New("mcle did not stop")
	}
	s.cmd = nil
	return errors.Join(err, os.RemoveAll(s.dir))
}
