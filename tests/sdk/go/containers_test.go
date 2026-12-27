package ibm

import (
	"strings"
	"testing"
	"time"

	"github.com/IBM-Cloud/container-services-go-sdk/kubernetesserviceapiv1"
	"github.com/IBM/go-sdk-core/v5/core"
)

const resourceGroup = "rg1"

// The client insists on one; MCLE ignores it.
const refreshToken = "not-a-refresh-token"

func containers(t *testing.T, tok string) *kubernetesserviceapiv1.KubernetesServiceApiV1 {
	t.Helper()
	// The client's own default URL is https://containers.cloud.ibm.com/global.
	c, err := kubernetesserviceapiv1.NewKubernetesServiceApiV1(&kubernetesserviceapiv1.KubernetesServiceApiV1Options{
		URL: base(t) + "/global", Authenticator: bearer(tok)})
	if err != nil {
		t.Fatal(err)
	}
	return c
}

func createCluster(c *kubernetesserviceapiv1.KubernetesServiceApiV1, name string) (*kubernetesserviceapiv1.CreateClusterResponse, *core.DetailedResponse, error) {
	o := c.NewVpcCreateClusterOptions(resourceGroup).SetName(name).SetProvider("vpc-gen2").SetKubeVersion("1.32.1")
	o.SetWorkerPool(&kubernetesserviceapiv1.VPCCreateClusterWorkerPool{
		Flavor: core.StringPtr("bx2.4x16"), WorkerCount: core.Int64Ptr(2), VpcID: core.StringPtr("vpc-1")})
	return c.VpcCreateCluster(o)
}

func TestContainersClusters(t *testing.T) {
	c := containers(t, token(t, "admin-key"))
	made, res, err := createCluster(c, "first")
	ok(t, res, err)
	id := *made.ClusterID
	_, res, err = createCluster(c, "first")
	want(t, 409, res, err)
	for _, bad := range []string{"1st", "has space", "this-name-is-far-too-long-for-a-cluster"} {
		_, res, err = createCluster(c, bad)
		want(t, 400, res, err)
	}
	second, res, err := createCluster(c, "second")
	ok(t, res, err)

	for _, named := range []string{id, "first"} {
		got, res, err := c.VpcGetCluster(c.NewVpcGetClusterOptions(named))
		ok(t, res, err)
		if *got.ID != id || *got.Name != "first" || *got.ResourceGroup != resourceGroup || *got.Provider != "vpc-gen2" ||
			*got.MasterKubeVersion != "1.32.1" || *got.WorkerCount != 2 || *got.State != "normal" ||
			*got.Lifecycle.MasterState != "deployed" || *got.Lifecycle.MasterStatus != "Ready" || got.CreatedDate == nil ||
			*got.Crn != "crn:v1:bluemix:public:containers-kubernetes:us-south:a/"+account+":"+id+"::" {
			t.Fatalf("%+v %+v", got, got.Lifecycle)
		}
		same, res, err := c.GetCluster(c.NewGetClusterOptions(named))
		ok(t, res, err)
		if *same.ID != id {
			t.Fatal(*same.ID)
		}
	}
	list, res, err := c.VpcGetClusters(c.NewVpcGetClustersOptions())
	ok(t, res, err)
	names := map[string]string{}
	for _, one := range list {
		names[*one.Name] = *one.ID
	}
	if len(list) != 2 || names["first"] != id || names["second"] != *second.ClusterID {
		t.Fatal(names)
	}
	_, res, err = c.VpcGetCluster(c.NewVpcGetClusterOptions("missing"))
	want(t, 404, res, err)
	_, res, err = c.GetCluster(c.NewGetClusterOptions("missing"))
	want(t, 404, res, err)

	// Without --kubernetes there is no API server a kubeconfig could reach.
	res, err = c.ApplyRBACAndGetKubeconfig(c.NewApplyRBACAndGetKubeconfigOptions(refreshToken).SetCluster("first").SetAdmin(true))
	want(t, 501, res, err)
	res, err = c.ApplyRBACAndGetKubeconfig(c.NewApplyRBACAndGetKubeconfigOptions(refreshToken).SetCluster("missing"))
	want(t, 404, res, err)

	res, err = c.RemoveCluster(c.NewRemoveClusterOptions("first").SetDeleteResources("true"))
	ok(t, res, err)
	if res.StatusCode != 204 {
		t.Fatal(res.StatusCode)
	}
	_, res, err = c.VpcGetCluster(c.NewVpcGetClusterOptions(id))
	want(t, 404, res, err)
	res, err = c.RemoveCluster(c.NewRemoveClusterOptions(id))
	want(t, 404, res, err)
	res, err = c.RemoveCluster(c.NewRemoveClusterOptions(*second.ClusterID))
	ok(t, res, err)
	list, res, err = c.VpcGetClusters(c.NewVpcGetClustersOptions())
	ok(t, res, err)
	if len(list) != 0 {
		t.Fatal(len(list))
	}
}

func TestContainersAccess(t *testing.T) {
	admin := token(t, "admin-key")
	root := containers(t, admin)
	a, res, err := createCluster(root, "a")
	ok(t, res, err)
	_, res, err = createCluster(root, "b")
	ok(t, res, err)

	who := newRestricted(t, admin)
	on := map[string]string{"serviceName": "containers-kubernetes", "serviceInstance": *a.ClusterID}
	allow(t, admin, who, "Viewer", on)
	c := containers(t, who.token)
	// A cluster is judged by its id, whether the request names it by id or by name.
	for _, named := range []string{*a.ClusterID, "a"} {
		_, res, err = c.VpcGetCluster(c.NewVpcGetClusterOptions(named))
		ok(t, res, err)
		_, res, err = c.GetCluster(c.NewGetClusterOptions(named))
		ok(t, res, err)
	}
	_, res, err = c.VpcGetCluster(c.NewVpcGetClusterOptions("b"))
	want(t, 403, res, err)
	_, res, err = c.GetCluster(c.NewGetClusterOptions("b"))
	want(t, 403, res, err)
	_, res, err = c.VpcGetClusters(c.NewVpcGetClustersOptions())
	want(t, 403, res, err)
	// A viewer creates nothing, removes nothing and gets no kubeconfig.
	_, res, err = createCluster(c, "c")
	want(t, 403, res, err)
	res, err = c.RemoveCluster(c.NewRemoveClusterOptions("a"))
	want(t, 403, res, err)
	kubeconfig := c.NewApplyRBACAndGetKubeconfigOptions(refreshToken).SetCluster("a")
	res, err = c.ApplyRBACAndGetKubeconfig(kubeconfig)
	want(t, 403, res, err)

	allow(t, admin, who, "Editor", on)
	res, err = c.ApplyRBACAndGetKubeconfig(kubeconfig)
	want(t, 501, res, err)
	res, err = c.RemoveCluster(c.NewRemoveClusterOptions("b"))
	want(t, 403, res, err)

	allow(t, admin, who, "Viewer", map[string]string{"serviceName": "containers-kubernetes"})
	list, res, err := c.VpcGetClusters(c.NewVpcGetClustersOptions())
	ok(t, res, err)
	if len(list) != 2 {
		t.Fatal(len(list))
	}

	denyOutside(t, admin, on)
	_, res, err = c.VpcGetCluster(c.NewVpcGetClusterOptions("a"))
	want(t, 403, res, err)
	res, err = c.RemoveCluster(c.NewRemoveClusterOptions("a"))
	want(t, 403, res, err)
}

// Run under --kubernetes with a stand-in container runtime.
func TestContainersKubeconfig(t *testing.T) {
	admin := token(t, "admin-key")
	c := containers(t, admin)
	_, res, err := createCluster(c, "live")
	ok(t, res, err)
	var got *kubernetesserviceapiv1.GetClusterResponse
	for end := time.Now().Add(20 * time.Second); ; time.Sleep(50 * time.Millisecond) {
		got, res, err = c.VpcGetCluster(c.NewVpcGetClusterOptions("live"))
		ok(t, res, err)
		if *got.State == "normal" {
			break
		}
		if time.Now().After(end) {
			t.Fatal(*got.State)
		}
	}
	if !strings.HasPrefix(*got.MasterURL, "https://127.0.0.1:") ||
		*got.ServiceEndpoints.PublicServiceEndpointURL != *got.MasterURL || *got.Lifecycle.MasterState != "deployed" {
		t.Fatal(*got.MasterURL, *got.Lifecycle.MasterState)
	}
	// The client discards the body of a kubeconfig, so only its type shows here.
	res, err = c.ApplyRBACAndGetKubeconfig(c.NewApplyRBACAndGetKubeconfigOptions(refreshToken).SetCluster("live").SetAdmin(true))
	ok(t, res, err)
	if kind := res.Headers.Get("Content-Type"); kind != "application/zip" {
		t.Fatal(kind)
	}
	res, err = c.ApplyRBACAndGetKubeconfig(c.NewApplyRBACAndGetKubeconfigOptions(refreshToken).SetCluster("live").SetFormat("yaml"))
	ok(t, res, err)
	if kind := res.Headers.Get("Content-Type"); kind != "application/yaml" {
		t.Fatal(kind)
	}
}
