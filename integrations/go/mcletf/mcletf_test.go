package mcletf

import (
	"context"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/sangmeshcp/MCLE/integrations/go/mcletest"
)

func need(t *testing.T, variable, name string) {
	t.Helper()
	if _, err := find("", variable, name); err != nil {
		t.Skipf("skipped: no %s binary (set %s or put it on PATH)", name, variable)
	}
}

func write(t *testing.T, dir, name, content string) {
	t.Helper()
	if err := os.MkdirAll(dir, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(dir, name), []byte(content), 0o600); err != nil {
		t.Fatal(err)
	}
}

func TestParsePlan(t *testing.T) {
	got, err := ParsePlan([]byte(`{"format_version":"1.2","resource_changes":[
		{"address":"a.new","change":{"actions":["create"]}},
		{"address":"a.changed","change":{"actions":["update"]}},
		{"address":"a.gone","change":{"actions":["delete"]}},
		{"address":"a.first_destroyed","change":{"actions":["delete","create"]}},
		{"address":"a.first_created","change":{"actions":["create","delete"]}},
		{"address":"a.same","change":{"actions":["no-op"]}},
		{"address":"data.a.read","change":{"actions":["read"]}},
		{"address":"a.left","deposed":"abc","change":{"actions":["delete"]}}]}`))
	if err != nil {
		t.Fatal(err)
	}
	want := Changes{"a.new": Create, "a.changed": Update, "a.gone": Delete,
		"a.first_destroyed": Replace, "a.first_created": Replace, "a.left (deposed abc)": Delete}
	if diff := want.Diff(got); diff != "" {
		t.Fatal(diff)
	}
	if _, err := ParsePlan([]byte(`{}`)); err == nil {
		t.Fatal("JSON that is not a plan was accepted")
	}
}

func TestDiffNamesEveryDifference(t *testing.T) {
	diff := Changes{"a.one": Update, "a.two": Create}.Diff(Changes{"a.one": Replace, "a.three": Delete})
	for _, want := range []string{"a.one: want update, got replace", "a.two: want create, got no change",
		"a.three: want no change, got delete"} {
		if !strings.Contains(diff, want) {
			t.Errorf("missing %q in:\n%s", want, diff)
		}
	}
}

func TestEnvVarsAreWhatTheEmulatorAdded(t *testing.T) {
	url, got := envVars(
		[]string{"HOME=/h", "HTTPS_PROXY=http://corp:1", "AWS_PROFILE=prod"},
		[]string{"HOME=/h", "HTTPS_PROXY=http://127.0.0.1:2", "AWS_PROFILE=prod", "IC_API_KEY=mcle",
			"MCLE_ENDPOINT=http://127.0.0.1:3", "SHLVL=1", "PWD=/p", ""})
	want := map[string]string{"HTTPS_PROXY": "http://127.0.0.1:2", "IC_API_KEY": "mcle",
		"MCLE_ENDPOINT": "http://127.0.0.1:3", "AWS_PROFILE": ""}
	if url != "http://127.0.0.1:3" || len(got) != len(want) {
		t.Fatalf("url %q, env %v", url, got)
	}
	for name, value := range want {
		if v, ok := got[name]; !ok || v != value {
			t.Errorf("%s = %q, want %q", name, v, value)
		}
	}
}

func TestSandboxServesAndStops(t *testing.T) {
	need(t, "MCLE_BIN", "mcle")
	// Terraform is only located here, not run.
	self, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	s := Start(t, WithTerraform(self))
	for _, name := range []string{"HTTPS_PROXY", "SSL_CERT_FILE", "AWS_ACCESS_KEY_ID",
		"ARM_CLIENT_ID", "GOOGLE_OAUTH_ACCESS_TOKEN", "OCI_CONFIG_FILE", "IC_API_KEY"} {
		if s.EnvVars[name] == "" {
			t.Errorf("%s is not set", name)
		}
	}
	s.Client(t).AssertNoGaps(mcletest.L2, mcletest.AllowNoCalls())
	proxyFiles := s.EnvVars["SSL_CERT_FILE"]
	if err := s.Close(); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(proxyFiles); !os.IsNotExist(err) {
		t.Errorf("the run's certificates were not removed: %v", err)
	}
}

func TestStartReportsABadFlag(t *testing.T) {
	need(t, "MCLE_BIN", "mcle")
	self, _ := os.Executable()
	_, err := New(context.Background(), WithTerraform(self), WithArgs("--no-such-flag"))
	if err == nil || !strings.Contains(err.Error(), "--no-such-flag") {
		t.Fatalf("err = %v", err)
	}
}

// terraform_data is built into Terraform, so these need no provider and no network.
const root = `
module "app" {
  source = "./module"
}
`

const v1 = `
resource "terraform_data" "kept" {
  input = "same"
}
resource "terraform_data" "changed" {
  input = "one"
}
resource "terraform_data" "replaced" {
  triggers_replace = "one"
}
resource "terraform_data" "removed" {}
`

const v2 = `
resource "terraform_data" "kept" {
  input = "same"
}
resource "terraform_data" "changed" {
  input = "two"
}
resource "terraform_data" "replaced" {
  triggers_replace = "two"
}
resource "terraform_data" "added" {}
`

func TestModuleUpgrade(t *testing.T) {
	need(t, "MCLE_BIN", "mcle")
	need(t, "TERRAFORM", "terraform")
	dir := t.TempDir()
	write(t, filepath.Join(dir, "root"), "main.tf", root)
	write(t, filepath.Join(dir, "v1"), "main.tf", v1)
	write(t, filepath.Join(dir, "v2"), "main.tf", v2)
	ModuleUpgrade{
		Root: filepath.Join(dir, "root"),
		From: filepath.Join(dir, "v1"),
		To:   filepath.Join(dir, "v2"),
		Want: Changes{
			"module.app.terraform_data.changed":  Update,
			"module.app.terraform_data.replaced": Replace,
			"module.app.terraform_data.removed":  Delete,
			"module.app.terraform_data.added":    Create,
		},
		Options: []Option{WithArgs("--strict=L2")},
	}.Run(t)
}

func TestRunReportsTerraformErrors(t *testing.T) {
	need(t, "MCLE_BIN", "mcle")
	need(t, "TERRAFORM", "terraform")
	s := Start(t)
	dir := t.TempDir()
	write(t, dir, "main.tf", `resource "terraform_data" {`)
	if _, err := s.Plan(context.Background(), dir); err == nil || !strings.Contains(err.Error(), "Error") {
		t.Fatalf("err = %v", err)
	}
}

func TestCopyTreeKeepsExecutableFiles(t *testing.T) {
	real := filepath.Join(t.TempDir(), "module")
	if err := os.Mkdir(real, 0o700); err != nil {
		t.Fatal(err)
	}
	for name, mode := range map[string]os.FileMode{"run.sh": 0o700, "main.tf": 0o600} {
		if err := os.WriteFile(filepath.Join(real, name), nil, mode); err != nil {
			t.Fatal(err)
		}
	}
	link := filepath.Join(t.TempDir(), "link")
	if err := os.Symlink(real, link); err != nil {
		t.Skip(err)
	}
	to := filepath.Join(t.TempDir(), "copy")
	if err := copyTree(link, to); err != nil {
		t.Fatal(err)
	}
	for name, executable := range map[string]bool{"run.sh": true, "main.tf": false} {
		info, err := os.Stat(filepath.Join(to, name))
		if err != nil || (info.Mode()&0o100 != 0) != executable {
			t.Fatal(name, info, err)
		}
	}
}
