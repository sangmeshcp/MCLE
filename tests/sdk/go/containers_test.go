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

type network struct {
	vpc     string
	subnets map[string]string
}

// newNetwork is a VPC with one subnet in each of two zones.
func newNetwork(t *testing.T, admin string) network {
	t.Helper()
	const host, query = "us-south.iaas.cloud.ibm.com", "?version=2024-01-01&generation=2"
	vpc := call(t, "POST", "/v1/vpcs"+query, admin, host, map[string]any{"name": "iks"})["id"].(string)
	n := network{vpc: vpc, subnets: map[string]string{}}
	for _, zone := range []string{"us-south-1", "us-south-2"} {
		n.subnets[zone] = call(t, "POST", "/v1/subnets"+query, admin, host, map[string]any{
			"name": "iks-" + zone, "vpc": map[string]any{"id": vpc},
			"zone": map[string]any{"name": zone}, "total_ipv4_address_count": 256})["id"].(string)
	}
	return n
}

func createCluster(c *kubernetesserviceapiv1.KubernetesServiceApiV1, n network, name string) (*kubernetesserviceapiv1.CreateClusterResponse, *core.DetailedResponse, error) {
	o := c.NewVpcCreateClusterOptions(resourceGroup).SetName(name).SetProvider("vpc-gen2").SetKubeVersion("1.32.1")
	o.SetWorkerPool(&kubernetesserviceapiv1.VPCCreateClusterWorkerPool{
		Flavor: core.StringPtr("bx2.4x16"), WorkerCount: core.Int64Ptr(2), VpcID: core.StringPtr(n.vpc),
		Zones: []kubernetesserviceapiv1.VPCCreateClusterWorkerPoolZone{
			{ID: core.StringPtr("us-south-1"), SubnetID: core.StringPtr(n.subnets["us-south-1"])}}})
	return c.VpcCreateCluster(o)
}

func TestContainersClusters(t *testing.T) {
	admin := token(t, "admin-key")
	c := containers(t, admin)
	net := newNetwork(t, admin)
	made, res, err := createCluster(c, net, "first")
	ok(t, res, err)
	id := *made.ClusterID
	_, res, err = createCluster(c, net, "first")
	want(t, 409, res, err)
	for _, bad := range []string{"1st", "has space", "this-name-is-far-too-long-for-a-cluster"} {
		_, res, err = createCluster(c, net, bad)
		want(t, 400, res, err)
	}
	second, res, err := createCluster(c, net, "second")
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
	classic, res, err := c.GetClusters(c.NewGetClustersOptions())
	ok(t, res, err)
	if len(classic) == 0 || classic[0].ID == nil || classic[0].Name == nil || classic[0].ResourceGroup == nil ||
		classic[0].State == nil || classic[0].MasterKubeVersion == nil {
		t.Fatalf("%+v", classic)
	}
	none, res, err := c.GetClusters(c.NewGetClustersOptions().SetXAuthResourceGroup("other-group"))
	ok(t, res, err)
	if len(none) != 0 {
		t.Fatal(len(none))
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
	net := newNetwork(t, admin)
	a, res, err := createCluster(root, net, "a")
	ok(t, res, err)
	_, res, err = createCluster(root, net, "b")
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
	_, res, err = c.GetClusters(c.NewGetClustersOptions())
	want(t, 403, res, err)
	// A viewer creates nothing, removes nothing and gets no kubeconfig.
	_, res, err = createCluster(c, net, "c")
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
	_, res, err := createCluster(c, newNetwork(t, admin), "live")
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

func TestContainersWorkerPools(t *testing.T) {
	admin := token(t, "admin-key")
	c := containers(t, admin)
	net := newNetwork(t, admin)
	cluster, res, err := createCluster(c, net, "pools")
	ok(t, res, err)
	id := *cluster.ClusterID

	pool := func(named string) *kubernetesserviceapiv1.GetWorkerPoolResponse {
		t.Helper()
		got, res, err := c.VpcGetWorkerPool(c.NewVpcGetWorkerPoolOptions("pools", named))
		ok(t, res, err)
		return got
	}
	workers := func(named string) []kubernetesserviceapiv1.GetWorkerResponse {
		t.Helper()
		o := c.NewVpcGetWorkersOptions("pools")
		if named != "" {
			o.SetPool(named)
		}
		got, res, err := c.VpcGetWorkers(o)
		ok(t, res, err)
		return got
	}
	// The cluster's creation made the default pool and its workers.
	def := pool("default")
	if *def.WorkerCount != 2 || *def.Flavor != "bx2.4x16" || len(def.Zones) != 1 || *def.Zones[0].ID != "us-south-1" {
		t.Fatalf("%+v", def)
	}
	if got := workers(""); len(got) != 2 || *got[0].PoolName != "default" || *got[0].Lifecycle.ActualState != "deployed" ||
		*got[0].Health.State != "normal" || *got[0].Location != "us-south-1" {
		t.Fatal(len(got))
	}

	create := c.NewVpcCreateWorkerPoolOptions().SetCluster("pools").SetName("extra").SetVpcID(net.vpc).
		SetFlavor("cx2.8x16").SetWorkerCount(3).SetLabels(map[string]string{"team": "a"})
	made, res, err := c.VpcCreateWorkerPool(create)
	ok(t, res, err)
	_, res, err = c.VpcCreateWorkerPool(create)
	want(t, 409, res, err)
	_, res, err = c.VpcCreateWorkerPool(c.NewVpcCreateWorkerPoolOptions().SetCluster("pools").SetName("bad").
		SetVpcID(net.vpc).SetFlavor("huge").SetWorkerCount(1))
	want(t, 400, res, err)
	extra := pool(*made.WorkerPoolID)
	if *extra.PoolName != "extra" || len(extra.Zones) != 0 || extra.Labels["team"] != "a" || len(workers("extra")) != 0 {
		t.Fatalf("%+v", extra)
	}

	addZone := func(zone, subnet string) (*core.DetailedResponse, error) {
		return c.VpcCreateWorkerPoolZone(c.NewVpcCreateWorkerPoolZoneOptions().SetCluster("pools").
			SetWorkerpool("extra").SetID(zone).SetSubnetID(subnet))
	}
	res, err = addZone("us-south-1", net.subnets["us-south-2"])
	want(t, 400, res, err)
	for zone, subnet := range net.subnets {
		res, err = addZone(zone, subnet)
		ok(t, res, err)
	}
	res, err = addZone("us-south-1", net.subnets["us-south-1"])
	want(t, 409, res, err)
	got, res, err := c.VpcGetCluster(c.NewVpcGetClusterOptions(id))
	ok(t, res, err)
	if len(workers("extra")) != 6 || *got.WorkerCount != 8 {
		t.Fatal(len(workers("extra")), *got.WorkerCount)
	}
	one, res, err := c.VpcGetWorker(c.NewVpcGetWorkerOptions("pools", *workers("extra")[0].ID))
	ok(t, res, err)
	if *one.PoolName != "extra" {
		t.Fatal(*one.PoolName)
	}
	_, res, err = c.VpcGetWorker(c.NewVpcGetWorkerOptions("pools", "kube-none"))
	want(t, 404, res, err)

	res, err = c.V2ResizeWorkerPool(c.NewV2ResizeWorkerPoolOptions().SetCluster("pools").SetWorkerpool("extra").SetSize(1))
	ok(t, res, err)
	res, err = c.V2ResizeWorkerPool(c.NewV2ResizeWorkerPoolOptions().SetCluster("pools").SetWorkerpool("extra").SetSize(-1))
	want(t, 400, res, err)
	if *pool("extra").WorkerCount != 1 || len(workers("extra")) != 2 {
		t.Fatal(len(workers("extra")))
	}
	res, err = c.PatchWorkerPool(c.NewPatchWorkerPoolOptions("pools", "extra").SetState("resizing").SetSizePerZone(2))
	ok(t, res, err)
	if len(workers("extra")) != 4 {
		t.Fatal(len(workers("extra")))
	}
	res, err = c.V2SetWorkerPoolLabels(c.NewV2SetWorkerPoolLabelsOptions().SetCluster("pools").SetWorkerpool("extra").
		SetLabels(map[string]string{"team": "b"}))
	ok(t, res, err)
	res, err = c.V2SetWorkerPoolTaints(c.NewV2SetWorkerPoolTaintsOptions().SetCluster("pools").SetWorkerpool("extra").
		SetTaints(map[string]string{"gpu": "yes:Sometimes"}))
	want(t, 400, res, err)
	res, err = c.V2SetWorkerPoolTaints(c.NewV2SetWorkerPoolTaintsOptions().SetCluster("pools").SetWorkerpool("extra").
		SetTaints(map[string]string{"gpu": "yes:NoSchedule"}))
	ok(t, res, err)
	if p := pool("extra"); p.Labels["team"] != "b" || p.Taints["gpu"] != "yes:NoSchedule" {
		t.Fatalf("%+v", p)
	}
	albs, res, err := c.V2GetClusterALBs(c.NewV2GetClusterALBsOptions("pools"))
	ok(t, res, err)
	if *albs.ID != id || len(albs.Alb) != 0 {
		t.Fatalf("%+v", albs)
	}

	res, err = c.RemoveWorkerPoolZone(c.NewRemoveWorkerPoolZoneOptions("pools", "extra", "us-south-2"))
	ok(t, res, err)
	res, err = c.RemoveWorkerPoolZone(c.NewRemoveWorkerPoolZoneOptions("pools", "extra", "us-south-2"))
	want(t, 404, res, err)
	if len(workers("extra")) != 2 {
		t.Fatal(len(workers("extra")))
	}
	res, err = c.RemoveWorkerPool(c.NewRemoveWorkerPoolOptions("pools", "extra"))
	ok(t, res, err)
	_, res, err = c.VpcGetWorkerPool(c.NewVpcGetWorkerPoolOptions("pools", "extra"))
	want(t, 404, res, err)
	if len(workers("")) != 2 {
		t.Fatal(len(workers("")))
	}
	res, err = c.RemoveWorkerPool(c.NewRemoveWorkerPoolOptions("pools", "default"))
	want(t, 409, res, err)
	res, err = c.RemoveCluster(c.NewRemoveClusterOptions("pools"))
	ok(t, res, err)
	_, res, err = c.VpcGetWorkerPool(c.NewVpcGetWorkerPoolOptions(id, "default"))
	want(t, 404, res, err)
}

func TestContainersWorkerPoolAccess(t *testing.T) {
	admin := token(t, "admin-key")
	root := containers(t, admin)
	net := newNetwork(t, admin)
	a, res, err := createCluster(root, net, "a")
	ok(t, res, err)
	_, res, err = createCluster(root, net, "b")
	ok(t, res, err)

	who := newRestricted(t, admin)
	on := map[string]string{"serviceName": "containers-kubernetes", "serviceInstance": *a.ClusterID}
	allow(t, admin, who, "Viewer", on)
	c := containers(t, who.token)
	resize := func(cluster string) (*core.DetailedResponse, error) {
		return c.V2ResizeWorkerPool(c.NewV2ResizeWorkerPoolOptions().SetCluster(cluster).SetWorkerpool("default").SetSize(3))
	}
	create := func(cluster string) (*core.DetailedResponse, error) {
		_, res, err := c.VpcCreateWorkerPool(c.NewVpcCreateWorkerPoolOptions().SetCluster(cluster).SetName("extra").
			SetVpcID(net.vpc).SetFlavor("bx2.4x16").SetWorkerCount(1))
		return res, err
	}
	// A viewer reads the pools and workers of the granted cluster and changes none.
	_, res, err = c.VpcGetWorkerPool(c.NewVpcGetWorkerPoolOptions("a", "default"))
	ok(t, res, err)
	_, res, err = c.VpcGetWorkers(c.NewVpcGetWorkersOptions("a"))
	ok(t, res, err)
	_, res, err = c.VpcGetWorkerPool(c.NewVpcGetWorkerPoolOptions("b", "default"))
	want(t, 403, res, err)
	_, res, err = c.VpcGetWorkers(c.NewVpcGetWorkersOptions("b"))
	want(t, 403, res, err)
	res, err = resize("a")
	want(t, 403, res, err)
	res, err = create("a")
	want(t, 403, res, err)
	res, err = c.RemoveWorkerPool(c.NewRemoveWorkerPoolOptions("a", "default"))
	want(t, 403, res, err)

	allow(t, admin, who, "Editor", on)
	res, err = create("a")
	ok(t, res, err)
	res, err = resize("a")
	ok(t, res, err)
	res, err = resize("b")
	want(t, 403, res, err)
	res, err = c.RemoveWorkerPool(c.NewRemoveWorkerPoolOptions("a", "extra"))
	ok(t, res, err)
}
