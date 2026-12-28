package ibm

import (
	"encoding/json"
	"testing"

	"github.com/IBM/go-sdk-core/v5/core"
	logs "github.com/IBM/logs-go-sdk/logsv0"
	atracker "github.com/IBM/platform-services-go-sdk/atrackerv2"
	router "github.com/IBM/platform-services-go-sdk/logsrouterv3"
)

const (
	logsA = "11111111-1111-4111-8111-111111111111"
	logsB = "22222222-2222-4222-8222-222222222222"
)

type collect struct {
	rows []string
	errs []error
}

func (c *collect) OnClose()          {}
func (c *collect) OnKeepAlive()      {}
func (c *collect) OnError(err error) { c.errs = append(c.errs, err) }
func (c *collect) OnData(res *core.DetailedResponse) {
	if item, is := res.Result.(*logs.QueryResponseStreamItem); is && item != nil && item.Result != nil {
		for _, r := range item.Result.Results {
			c.rows = append(c.rows, *r.UserData)
		}
	}
}

func query(t *testing.T, tok, guid, q string) *collect {
	t.Helper()
	c, err := logs.NewLogsV0(&logs.LogsV0Options{URL: base(t), Authenticator: bearer(tok)})
	if err != nil {
		t.Fatal(err)
	}
	c.SetDefaultHeaders(map[string][]string{"Host": {guid + ".api.us-south.logs.cloud.ibm.com"}})
	got := &collect{}
	c.Query(&logs.QueryOptions{Query: core.StringPtr(q), Metadata: &logs.ApisDataprimeV1Metadata{
		Syntax: core.StringPtr("lucene")}}, got)
	return got
}

func TestCloudLogsQuery(t *testing.T) {
	admin := token(t, "admin-key")
	for guid, text := range map[string]string{logsA: "from-a", logsB: "from-b"} {
		call(t, "POST", "/logs/v1/singles", admin, guid+".ingress.us-south.logs.cloud.ibm.com", []any{
			map[string]any{"applicationName": "app", "subsystemName": "web", "severity": 5,
				"text": map[string]any{"message": text}}})
	}
	got := query(t, admin, logsA, "*")
	if len(got.errs) > 0 || len(got.rows) != 1 {
		t.Fatal(got.errs, got.rows)
	}
	var row map[string]any
	if err := json.Unmarshal([]byte(got.rows[0]), &row); err != nil || row["message"] != "from-a" {
		t.Fatal(got.rows[0])
	}
	if got := query(t, admin, logsB, "message:from-a"); len(got.rows) != 0 || len(got.errs) > 0 {
		t.Fatal(got.errs, got.rows)
	}

	who := newRestricted(t, admin)
	allow(t, admin, who, "Manager", map[string]string{"serviceName": "logs", "serviceInstance": logsA})
	if got := query(t, who.token, logsA, "*"); len(got.rows) != 1 {
		t.Fatal("allowed instance", got.errs, got.rows)
	}
	if got := query(t, who.token, logsB, "*"); len(got.errs) == 0 {
		t.Fatal("other instance was readable", got.rows)
	}
}

func TestEventRouting(t *testing.T) {
	admin := token(t, "admin-key")
	c, err := atracker.NewAtrackerV2(&atracker.AtrackerV2Options{URL: base(t), Authenticator: bearer(admin)})
	if err != nil {
		t.Fatal(err)
	}
	c.SetDefaultHeaders(map[string][]string{"Host": {"us-south.atracker.cloud.ibm.com"}})
	endpoint := &atracker.CloudLogsEndpointPrototype{TargetCRN: core.StringPtr(
		"crn:v1:bluemix:public:logs:us-south:a/" + account + ":" + logsA + "::")}
	options := c.NewCreateTargetOptions("audit", "cloud_logs").SetCloudlogsEndpoint(endpoint)
	target, res, err := c.CreateTarget(options)
	ok(t, res, err)
	_, res, err = c.CreateTarget(options)
	want(t, 409, res, err)
	_, res, err = c.CreateTarget(c.NewCreateTargetOptions("bad", "tape"))
	want(t, 400, res, err)
	targets, res, err := c.ListTargets(c.NewListTargetsOptions())
	ok(t, res, err)
	if len(targets.Targets) != 1 || *targets.Targets[0].ID != *target.ID {
		t.Fatal(targets.Targets)
	}
	got, res, err := c.GetTarget(c.NewGetTargetOptions(*target.ID))
	ok(t, res, err)
	if *got.Name != "audit" || *got.TargetType != "cloud_logs" {
		t.Fatal(got)
	}
	replaced, res, err := c.ReplaceTarget(c.NewReplaceTargetOptions(*target.ID).SetName("audit2").SetCloudlogsEndpoint(endpoint))
	ok(t, res, err)
	if *replaced.Name != "audit2" {
		t.Fatal(replaced)
	}

	rules := []atracker.RulePrototype{{TargetIds: []string{*target.ID}, Locations: []string{"*"}}}
	route, res, err := c.CreateRoute(c.NewCreateRouteOptions("all", rules))
	ok(t, res, err)
	routes, res, err := c.ListRoutes(c.NewListRoutesOptions())
	ok(t, res, err)
	if len(routes.Routes) != 1 {
		t.Fatal(routes.Routes)
	}
	_, res, err = c.GetRoute(c.NewGetRouteOptions(*route.ID))
	ok(t, res, err)
	changed, res, err := c.ReplaceRoute(c.NewReplaceRouteOptions(*route.ID, "everything", rules))
	ok(t, res, err)
	if *changed.Name != "everything" {
		t.Fatal(changed)
	}

	_, res, err = c.GetSettings(c.NewGetSettingsOptions())
	ok(t, res, err)
	settings, res, err := c.PutSettings(c.NewPutSettingsOptions("eu-de", true).SetDefaultTargets([]string{*target.ID}))
	ok(t, res, err)
	if *settings.MetadataRegionPrimary != "eu-de" || len(settings.DefaultTargets) != 1 {
		t.Fatal(settings)
	}

	_, res, err = c.DeleteTarget(c.NewDeleteTargetOptions(*target.ID))
	if status(t, res, err) != 409 {
		t.Fatal("a routed target was deleted")
	}

	who := newRestricted(t, admin)
	allow(t, admin, who, "Viewer", map[string]string{"serviceName": "atracker"})
	other, _ := atracker.NewAtrackerV2(&atracker.AtrackerV2Options{URL: base(t), Authenticator: bearer(who.token)})
	other.SetDefaultHeaders(map[string][]string{"Host": {"us-south.atracker.cloud.ibm.com"}})
	_, res, err = other.GetRoute(other.NewGetRouteOptions(*route.ID))
	ok(t, res, err)
	res, err = other.DeleteRoute(other.NewDeleteRouteOptions(*route.ID))
	want(t, 403, res, err)
	iamMode(t, "audit")

	res, err = c.DeleteRoute(c.NewDeleteRouteOptions(*route.ID))
	ok(t, res, err)
	_, res, err = c.DeleteTarget(c.NewDeleteTargetOptions(*target.ID))
	ok(t, res, err)
	_, res, err = c.GetTarget(c.NewGetTargetOptions(*target.ID))
	want(t, 404, res, err)
}

func TestLogsRouting(t *testing.T) {
	admin := token(t, "admin-key")
	client := func(tok string) *router.LogsRouterV3 {
		c, err := router.NewLogsRouterV3(&router.LogsRouterV3Options{URL: base(t) + "/v3", Authenticator: bearer(tok)})
		if err != nil {
			t.Fatal(err)
		}
		c.SetDefaultHeaders(map[string][]string{"Host": {"api.us-south.logs-router.cloud.ibm.com"}})
		return c
	}
	c := client(admin)
	crn := "crn:v1:bluemix:public:logs:us-south:a/" + account + ":" + logsA + "::"
	target, res, err := c.CreateTarget(c.NewCreateTargetOptions("platform", crn))
	ok(t, res, err)
	_, res, err = c.CreateTarget(c.NewCreateTargetOptions("bad", "crn:v1:bluemix:public:kms:us-south:::"))
	want(t, 400, res, err)
	list, res, err := c.ListTargets(c.NewListTargetsOptions())
	ok(t, res, err)
	if len(list.Targets) != 1 {
		t.Fatal(list.Targets)
	}
	updated, res, err := c.UpdateTarget(c.NewUpdateTargetOptions(*target.ID).SetName("platform2"))
	ok(t, res, err)
	if *updated.Name != "platform2" {
		t.Fatal(updated)
	}
	_, res, err = c.GetTarget(c.NewGetTargetOptions(*target.ID))
	ok(t, res, err)

	who := newRestricted(t, admin)
	allow(t, admin, who, "Viewer", map[string]string{"serviceName": "logs-router"})
	other := client(who.token)
	_, res, err = other.GetTarget(other.NewGetTargetOptions(*target.ID))
	ok(t, res, err)
	res, err = other.DeleteTarget(other.NewDeleteTargetOptions(*target.ID))
	want(t, 403, res, err)
	iamMode(t, "audit")

	res, err = c.DeleteTarget(c.NewDeleteTargetOptions(*target.ID))
	ok(t, res, err)
	_, res, err = c.GetTarget(c.NewGetTargetOptions(*target.ID))
	want(t, 404, res, err)
}
