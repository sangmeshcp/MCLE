// Package mcletc runs MCLE in a container and hands back an mcletest client. It is a separate
// module so that mcletest itself needs only the standard library.
package mcletc

import (
	"context"
	"net"
	"strconv"
	"testing"
	"time"

	"github.com/docker/docker/api/types/container"
	"github.com/docker/go-connections/nat"
	"github.com/testcontainers/testcontainers-go"
	"github.com/testcontainers/testcontainers-go/wait"

	"github.com/sangmeshcp/MCLE/integrations/go/mcletest"
)

// Start runs image, which must be built from this repository, and removes the container when
// the test ends. args are added to `mcle start`. Wire protocol ports are not published.
func Start(t testing.TB, image string, args ...string) *mcletest.Client {
	t.Helper()
	ctx := context.Background()
	// The same port inside and outside, so that URLs MCLE generates work from the host.
	port, err := freePort()
	if err != nil {
		t.Fatalf("mcletc: %v", err)
	}
	p := strconv.Itoa(port)
	natPort := nat.Port(p + "/tcp")
	c, err := testcontainers.GenericContainer(ctx, testcontainers.GenericContainerRequest{
		ContainerRequest: testcontainers.ContainerRequest{
			Image:        image,
			Cmd:          append([]string{"start", "--port", p}, args...),
			Env:          map[string]string{"MCLE_ENDPOINT": "http://localhost:" + p},
			ExposedPorts: []string{p + "/tcp"},
			HostConfigModifier: func(h *container.HostConfig) {
				h.PortBindings = nat.PortMap{natPort: {{HostPort: p}}}
			},
			WaitingFor: wait.ForHTTP("/_mcle/ready").WithPort(natPort).
				WithStartupTimeout(time.Minute),
		},
		Started: true,
	})
	testcontainers.CleanupContainer(t, c)
	if err != nil {
		t.Fatalf("mcletc: %v", err)
	}
	host, err := c.Host(ctx)
	if err != nil {
		t.Fatalf("mcletc: %v", err)
	}
	inst, err := mcletest.Connect(ctx, "http://"+net.JoinHostPort(host, p), true)
	if err != nil {
		t.Fatalf("mcletc: %v", err)
	}
	return inst.Client(t)
}

func freePort() (int, error) {
	l, err := net.Listen("tcp", ":0")
	if err != nil {
		return 0, err
	}
	defer l.Close()
	return l.Addr().(*net.TCPAddr).Port, nil
}
