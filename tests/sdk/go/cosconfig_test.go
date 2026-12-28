package ibm

import (
	"testing"

	"github.com/IBM/go-sdk-core/v5/core"
	rc "github.com/IBM/ibm-cos-sdk-go-config/v2/resourceconfigurationv1"
)

const (
	s3   = "s3.us-south.cloud-object-storage.appdomain.cloud"
	plan = "cloud-object-storage-standard"
)

func resourceConfiguration(t *testing.T, tok string) *rc.ResourceConfigurationV1 {
	t.Helper()
	c, err := rc.NewResourceConfigurationV1(&rc.ResourceConfigurationV1Options{URL: base(t) + "/v1", Authenticator: bearer(tok)})
	if err != nil {
		t.Fatal(err)
	}
	c.SetDefaultHeaders(map[string][]string{"Host": {"config.cloud-object-storage.cloud.ibm.com"}})
	return c
}

func bucket(t *testing.T, admin, name string) string {
	t.Helper()
	cos := instance(t, admin, "cos-"+name, "standard", map[string]any{
		"target": "crn:v1:bluemix:public:globalcatalog::::deployment:" + plan + "-global"})
	call(t, "PUT", "/"+name, admin, s3, []byte{}, [2]string{"ibm-service-instance-id", cos["id"].(string)})
	return cos["guid"].(string)
}

func TestBucketConfig(t *testing.T) {
	admin := token(t, "admin-key")
	c := resourceConfiguration(t, admin)
	bucket(t, admin, "bkt-a")
	get := func() *rc.Bucket {
		b, res, err := c.GetBucketConfig(c.NewGetBucketConfigOptions("bkt-a"))
		ok(t, res, err)
		return b
	}
	if b := get(); *b.Name != "bkt-a" || *b.ObjectCount != 0 || *b.BytesUsed != 0 || b.TimeCreated == nil || b.Crn == nil {
		t.Fatal(b)
	}
	call(t, "PUT", "/bkt-a/one", admin, s3, []byte("12345"))
	call(t, "PUT", "/bkt-a/two", admin, s3, []byte("123"))
	call(t, "PUT", "/bkt-a/one", admin, s3, []byte("1234567"))
	if b := get(); *b.ObjectCount != 2 || *b.BytesUsed != 10 || *b.NoncurrentObjectCount != 0 {
		t.Fatal(*b.ObjectCount, *b.BytesUsed)
	}
	// With versioning, replaced and deleted objects are counted apart.
	call(t, "PUT", "/bkt-a?versioning", admin, s3,
		[]byte("<VersioningConfiguration><Status>Enabled</Status></VersioningConfiguration>"))
	call(t, "PUT", "/bkt-a/one", admin, s3, []byte("1"))
	call(t, "DELETE", "/bkt-a/two", admin, s3, nil)
	b := get()
	if *b.ObjectCount != 1 || *b.BytesUsed != 1 || *b.NoncurrentObjectCount != 2 || *b.NoncurrentBytesUsed != 10 ||
		*b.DeleteMarkerCount != 1 {
		t.Fatal(*b.ObjectCount, *b.BytesUsed, *b.NoncurrentObjectCount, *b.NoncurrentBytesUsed, *b.DeleteMarkerCount)
	}
	_, res, err := c.GetBucketConfig(c.NewGetBucketConfigOptions("bkt-none"))
	want(t, 404, res, err)

	// The update is stored and read back, under an entity tag.
	patch := func(p map[string]any, tag *string) (*core.DetailedResponse, error) {
		o := c.NewUpdateBucketConfigOptions("bkt-a").SetBucketPatch(p)
		o.IfMatch = tag
		return c.UpdateBucketConfig(o)
	}
	res, err = patch(map[string]any{"hard_quota": 100, "firewall": map[string]any{"allowed_ip": []string{"192.0.2.1"}}}, nil)
	ok(t, res, err)
	if b := get(); *b.HardQuota != 100 || b.Firewall.AllowedIp[0] != "192.0.2.1" {
		t.Fatal(b)
	}
	res, err = patch(map[string]any{"hard_quota": 1}, core.StringPtr(`"stale"`))
	want(t, 412, res, err)
	res, err = patch(map[string]any{"hard_quota": -1}, nil)
	want(t, 400, res, err)
}

func TestBucketConfigAccess(t *testing.T) {
	admin := token(t, "admin-key")
	guid := bucket(t, admin, "bkt-a")
	bucket(t, admin, "bkt-b")
	who := newRestricted(t, admin)
	on := map[string]string{"serviceName": "cloud-object-storage", "serviceInstance": guid,
		"resourceType": "bucket", "resource": "bkt-a"}
	allow(t, admin, who, "Viewer", on)
	c := resourceConfiguration(t, who.token)
	_, res, err := c.GetBucketConfig(c.NewGetBucketConfigOptions("bkt-a"))
	ok(t, res, err)
	_, res, err = c.GetBucketConfig(c.NewGetBucketConfigOptions("bkt-b"))
	want(t, 403, res, err)
	// A viewer changes nothing.
	change := c.NewUpdateBucketConfigOptions("bkt-a").SetBucketPatch(map[string]any{"hard_quota": 5})
	res, err = c.UpdateBucketConfig(change)
	want(t, 403, res, err)
	allow(t, admin, who, "Manager", on)
	res, err = c.UpdateBucketConfig(change)
	ok(t, res, err)
	denyOutside(t, admin, on)
	_, res, err = c.GetBucketConfig(c.NewGetBucketConfigOptions("bkt-a"))
	want(t, 403, res, err)
}
