package mcletf

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io/fs"
	"os"
	"os/exec"
	"path/filepath"
	"sort"
	"strings"
	"testing"
)

// Action is what a plan does to one resource.
type Action string

const (
	Create  Action = "create"
	Update  Action = "update"
	Replace Action = "replace"
	Delete  Action = "delete"
)

// Changes maps resource addresses, such as "module.app.aws_sqs_queue.jobs", to what a plan
// does to them. Resources the plan leaves alone and data source reads are left out.
type Changes map[string]Action

func (c Changes) String() string {
	addresses := make([]string, 0, len(c))
	for a := range c {
		addresses = append(addresses, a)
	}
	sort.Strings(addresses)
	lines := make([]string, len(addresses))
	for i, a := range addresses {
		lines[i] = fmt.Sprintf("  %s %s", c[a], a)
	}
	if len(lines) == 0 {
		return "  (no changes)"
	}
	return strings.Join(lines, "\n")
}

// Diff describes how got differs from c, one line per address, or returns "".
func (c Changes) Diff(got Changes) string {
	var lines []string
	for address, want := range c {
		if have, ok := got[address]; !ok {
			lines = append(lines, fmt.Sprintf("  %s: want %s, got no change", address, want))
		} else if have != want {
			lines = append(lines, fmt.Sprintf("  %s: want %s, got %s", address, want, have))
		}
	}
	for address, have := range got {
		if _, ok := c[address]; !ok {
			lines = append(lines, fmt.Sprintf("  %s: want no change, got %s", address, have))
		}
	}
	sort.Strings(lines)
	return strings.Join(lines, "\n")
}

// ParsePlan reads the output of `terraform show -json <plan file>`.
func ParsePlan(planJSON []byte) (Changes, error) {
	var plan struct {
		FormatVersion   string `json:"format_version"`
		ResourceChanges []struct {
			Address string `json:"address"`
			Deposed string `json:"deposed"`
			Change  struct {
				Actions []string `json:"actions"`
			} `json:"change"`
		} `json:"resource_changes"`
	}
	if err := json.Unmarshal(planJSON, &plan); err != nil {
		return nil, fmt.Errorf("plan JSON: %w", err)
	}
	if plan.FormatVersion == "" {
		return nil, errors.New("plan JSON: no format_version; is this `terraform show -json` output?")
	}
	changes := Changes{}
	for _, r := range plan.ResourceChanges {
		action := strings.Join(r.Change.Actions, ",")
		switch action {
		case "no-op", "read":
			continue
		case "delete,create", "create,delete":
			action = string(Replace)
		}
		address := r.Address
		if r.Deposed != "" {
			address += " (deposed " + r.Deposed + ")"
		}
		changes[address] = Action(action)
	}
	return changes, nil
}

// Run runs Terraform in dir against the sandbox and returns its standard output.
func (s *Sandbox) Run(ctx context.Context, dir string, args ...string) ([]byte, error) {
	cmd := exec.CommandContext(ctx, s.Terraform, args...)
	cmd.Dir = dir
	cmd.Env = os.Environ()
	for name, value := range s.EnvVars {
		cmd.Env = append(cmd.Env, name+"="+value)
	}
	var stdout, stderr bytes.Buffer
	cmd.Stdout, cmd.Stderr = &stdout, &stderr
	if err := cmd.Run(); err != nil {
		return stdout.Bytes(), fmt.Errorf("terraform %s: %w\n%s%s",
			strings.Join(args, " "), err, stdout.Bytes(), stderr.Bytes())
	}
	return stdout.Bytes(), nil
}

// Plan plans dir, which must be initialized, and returns what the plan would do. args are
// added to `terraform plan`, such as "-var=name=x".
func (s *Sandbox) Plan(ctx context.Context, dir string, args ...string) (Changes, error) {
	tmp, err := os.MkdirTemp("", "mcle-plan-")
	if err != nil {
		return nil, err
	}
	defer os.RemoveAll(tmp)
	file := filepath.Join(tmp, "plan")
	args = append([]string{"plan", "-input=false", "-no-color", "-out=" + file}, args...)
	if _, err := s.Run(ctx, dir, args...); err != nil {
		return nil, err
	}
	out, err := s.Run(ctx, dir, "show", "-json", file)
	if err != nil {
		return nil, err
	}
	return ParsePlan(out)
}

const (
	emulatorState  = "mcle-state.json"
	terraformState = "terraform.tfstate"
)

func (s *Sandbox) state(ctx context.Context, verb, file string) error {
	cmd := exec.CommandContext(ctx, s.mcle, "state", verb, "--url", s.url, "--file", file)
	if out, err := cmd.CombinedOutput(); err != nil {
		return fmt.Errorf("mcle state %s: %w\n%s", verb, err, out)
	}
	return nil
}

// Save writes a snapshot of an applied configuration into snapshot: the emulator's state
// (`mcle state export`) and dir's local Terraform state.
func (s *Sandbox) Save(ctx context.Context, dir, snapshot string) error {
	if err := os.MkdirAll(snapshot, 0o700); err != nil {
		return err
	}
	if err := s.state(ctx, "export", filepath.Join(snapshot, emulatorState)); err != nil {
		return err
	}
	return copyFile(filepath.Join(dir, terraformState), filepath.Join(snapshot, terraformState))
}

// Load restores a snapshot that Save wrote, into this sandbox and into dir.
func (s *Sandbox) Load(ctx context.Context, dir, snapshot string) error {
	if err := s.state(ctx, "import", filepath.Join(snapshot, emulatorState)); err != nil {
		return err
	}
	return copyFile(filepath.Join(snapshot, terraformState), filepath.Join(dir, terraformState))
}

func copyFile(from, to string) error {
	return copyAs(from, to, 0o600)
}

func copyAs(from, to string, mode fs.FileMode) error {
	data, err := os.ReadFile(from)
	if err != nil {
		return err
	}
	return os.WriteFile(to, data, mode)
}

// Copies a configuration without what an earlier Terraform run left in it.
func copyTree(from, to string) error {
	from, err := filepath.EvalSymlinks(from) // WalkDir does not follow a root that is a link
	if err != nil {
		return err
	}
	return filepath.WalkDir(from, func(path string, d fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		rel, err := filepath.Rel(from, path)
		if err != nil {
			return err
		}
		target := filepath.Join(to, rel)
		switch {
		case d.IsDir() && d.Name() == ".terraform":
			return fs.SkipDir
		case d.IsDir():
			return os.MkdirAll(target, 0o700)
		case strings.HasPrefix(d.Name(), terraformState):
			return nil
		}
		info, err := os.Stat(path)
		if err != nil {
			return err
		}
		return copyAs(path, target, 0o600|info.Mode()&0o100)
	})
}

// ModuleUpgrade is a test that upgrading a module changes exactly what it should.
type ModuleUpgrade struct {
	// Root is a configuration that calls the module with `source = "./module"`, and uses
	// local state.
	Root string
	// From and To are the module directories of the old and the new version.
	From, To string
	// Want is every change the upgrade plan must make.
	Want Changes
	// Options configure the two sandboxes.
	Options []Option
}

// Run applies From, checks that a second plan is empty, and saves a snapshot. In a second
// sandbox it restores the snapshot, plans To and compares the plan with Want. It then applies
// To and checks that nothing is left to change.
func (u ModuleUpgrade) Run(t testing.TB) {
	t.Helper()
	ctx := context.Background()
	check := func(err error) {
		t.Helper()
		if err != nil {
			t.Fatalf("mcletf: %v", err)
		}
	}
	// A working copy of Root with one module version in ./module, initialized.
	workdir := func(s *Sandbox, module string) string {
		t.Helper()
		dir := t.TempDir()
		check(copyTree(u.Root, dir))
		check(os.RemoveAll(filepath.Join(dir, "module")))
		check(copyTree(module, filepath.Join(dir, "module")))
		_, err := s.Run(ctx, dir, "init", "-input=false", "-no-color")
		check(err)
		return dir
	}
	apply := func(s *Sandbox, dir, version string) {
		t.Helper()
		_, err := s.Run(ctx, dir, "apply", "-auto-approve", "-input=false", "-no-color")
		check(err)
		left, err := s.Plan(ctx, dir)
		check(err)
		if len(left) > 0 {
			t.Fatalf("mcletf: %s does not converge; the plan after apply has:\n%s", version, left)
		}
	}

	snapshot := t.TempDir()
	old := Start(t, u.Options...)
	dir := workdir(old, u.From)
	apply(old, dir, u.From)
	check(old.Save(ctx, dir, snapshot))

	upgraded := Start(t, u.Options...)
	dir = workdir(upgraded, u.To)
	check(upgraded.Load(ctx, dir, snapshot))
	got, err := upgraded.Plan(ctx, dir)
	check(err)
	if diff := u.Want.Diff(got); diff != "" {
		t.Fatalf("mcletf: the upgrade plan is not the expected one:\n%s", diff)
	}
	apply(upgraded, dir, u.To)
}
