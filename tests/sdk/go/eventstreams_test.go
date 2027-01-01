package ibm

import (
	"encoding/json"
	"strings"
	"testing"

	es "github.com/IBM/eventstreams-go-sdk/pkg/adminrestv1"
	"github.com/IBM/go-sdk-core/v5/core"
)

func topicsClient(t *testing.T, auth core.Authenticator, guid string) *es.AdminrestV1 {
	t.Helper()
	c, err := es.NewAdminrestV1(&es.AdminrestV1Options{URL: base(t), Authenticator: auth})
	if err != nil {
		t.Fatal(err)
	}
	c.SetDefaultHeaders(map[string][]string{"Host": {topicsHost(guid)}})
	return c
}

func topicsHost(guid string) string {
	return guid + ".svc01.us-south.eventstreams.cloud.ibm.com"
}

func newTopics(t *testing.T, admin, name string) string {
	t.Helper()
	return instance(t, admin, name, "messagehub-standard", nil)["guid"].(string)
}

func setting(name, value string) es.TopicUpdateRequestConfigsItem {
	return es.TopicUpdateRequestConfigsItem{Name: &name, Value: &value}
}

// refused checks the status and the Event Streams error body, whose code is the status
// followed by the Kafka error.
func refused(t *testing.T, code, kafka int, res *core.DetailedResponse, err error) {
	t.Helper()
	want(t, code, res, err)
	var body struct {
		Code     int    `json:"error_code"`
		Message  string `json:"message"`
		Incident string `json:"incident_id"`
	}
	raw, _ := json.Marshal(res.Result)
	if len(res.RawResult) > 0 {
		raw = res.RawResult
	}
	if err := json.Unmarshal(raw, &body); err != nil {
		t.Fatal(err)
	}
	if body.Code != code*100+kafka || body.Message == "" ||
		body.Incident != res.Headers.Get("X-Global-Transaction-Id") {
		t.Fatalf("%s %v", raw, res.Headers)
	}
}

func TestEventStreamsTopics(t *testing.T) {
	admin := token(t, "admin-key")
	guid := newTopics(t, admin, "topics")
	c := topicsClient(t, bearer(admin), guid)

	// partition_count wins over partitions.
	retention, hour := "retention.ms", "3600000"
	res, err := c.CreateTopic(c.NewCreateTopicOptions().SetName("orders").SetPartitions(5).SetPartitionCount(2).
		SetConfigs([]es.TopicCreateRequestConfigsItem{{Name: &retention, Value: &hour}}))
	ok(t, res, err)
	want(t, 202, res, err)
	for _, name := range []string{"orders-eu", "audit"} {
		res, err = c.CreateTopic(c.NewCreateTopicOptions().SetName(name))
		ok(t, res, err)
	}
	res, err = c.CreateTopic(c.NewCreateTopicOptions().SetName("orders"))
	refused(t, 422, 36, res, err)
	res, err = c.CreateTopic(c.NewCreateTopicOptions().SetName("not valid"))
	refused(t, 422, 17, res, err)
	res, err = c.CreateTopic(c.NewCreateTopicOptions().SetName("big").SetPartitionCount(1001))
	refused(t, 422, 37, res, err)

	got, res, err := c.GetTopic(c.NewGetTopicOptions("orders"))
	ok(t, res, err)
	if *got.Partitions != 2 || *got.RetentionMs != 3600000 || *got.CleanupPolicy != "delete" ||
		*got.Configs.SegmentBytes != "1073741824" || len(got.ReplicaAssignments) != 2 {
		t.Fatal(res)
	}
	_, res, err = c.GetTopic(c.NewGetTopicOptions("absent"))
	refused(t, 404, 3, res, err)

	names := func(o *es.ListTopicsOptions) (string, *core.DetailedResponse) {
		t.Helper()
		list, res, err := c.ListTopics(o)
		ok(t, res, err)
		var out []string
		for _, d := range list {
			out = append(out, *d.Name)
		}
		return strings.Join(out, " "), res
	}
	for filter, expected := range map[string]string{
		"orders": "orders", "orders*": "orders orders-eu", "*-eu": "orders-eu", "none*": "",
	} {
		if got, _ := names(c.NewListTopicsOptions().SetTopicFilter(filter)); got != expected {
			t.Fatalf("%s: %q", filter, got)
		}
	}
	page, res := names(c.NewListTopicsOptions().SetPerPage(2).SetPage(1))
	if link := res.Headers.Get("Link"); page != "audit orders" || res.Headers.Get("X-Total-Count") != "3" ||
		!strings.Contains(link, `page=2&per_page=2>; rel="next"`) || strings.Contains(link, `"prev"`) {
		t.Fatal(page, res.Headers)
	}
	if page, _ := names(c.NewListTopicsOptions().SetPerPage(2).SetPage(2)); page != "orders-eu" {
		t.Fatal(page)
	}

	res, err = c.UpdateTopic(c.NewUpdateTopicOptions("orders").SetNewTotalPartitionCount(1))
	refused(t, 422, 37, res, err)
	res, err = c.UpdateTopic(c.NewUpdateTopicOptions("orders").SetConfigs(
		[]es.TopicUpdateRequestConfigsItem{setting("no.such", "1")}))
	refused(t, 422, 40, res, err)
	res, err = c.UpdateTopic(c.NewUpdateTopicOptions("absent").SetNewTotalPartitionCount(3))
	refused(t, 404, 3, res, err)
	res, err = c.UpdateTopic(c.NewUpdateTopicOptions("orders").SetNewTotalPartitionCount(3).SetConfigs(
		[]es.TopicUpdateRequestConfigsItem{setting("cleanup.policy", "compact"),
			{Name: &retention, ResetToDefault: core.BoolPtr(true)}}))
	ok(t, res, err)
	got, res, err = c.GetTopic(c.NewGetTopicOptions("orders"))
	ok(t, res, err)
	if *got.Partitions != 3 || *got.CleanupPolicy != "compact" || *got.RetentionMs != 604800000 {
		t.Fatal(res)
	}

	res, err = c.DeleteTopic(c.NewDeleteTopicOptions("orders"))
	ok(t, res, err)
	res, err = c.DeleteTopic(c.NewDeleteTopicOptions("orders"))
	refused(t, 404, 3, res, err)

	gone := topicsClient(t, bearer(admin), "00000000-0000-0000-0000-000000000000")
	_, res, err = gone.ListTopics(gone.NewListTopicsOptions())
	want(t, 404, res, err)
}

func TestEventStreamsRecords(t *testing.T) {
	admin := token(t, "admin-key")
	guid := newTopics(t, admin, "records")
	c := topicsClient(t, bearer(admin), guid)
	res, err := c.CreateTopic(c.NewCreateTopicOptions().SetName("orders"))
	ok(t, res, err)
	produce := func() float64 {
		sent := call(t, "POST", "/v2/topics/orders/records", admin, topicsHost(guid), map[string]any{
			"value": map[string]string{"type": "text", "data": "x"}})
		return sent["metadata"].(map[string]any)["offset"].(float64)
	}
	for range 3 {
		produce()
	}
	cut := func(topic string, partition, before int64) (*core.DetailedResponse, error) {
		return c.DeleteTopicRecords(c.NewDeleteTopicRecordsOptions(topic).SetRecordsToDelete(
			[]es.RecordDeleteRequestRecordsToDeleteItem{{Partition: &partition, BeforeOffset: &before}}))
	}
	res, err = cut("orders", 0, 2)
	ok(t, res, err)
	// The first two records are gone, so an offset among them no longer exists.
	res, err = cut("orders", 0, 1)
	refused(t, 404, 1, res, err)
	res, err = cut("orders", 0, 4)
	refused(t, 404, 1, res, err)
	res, err = cut("orders", 7, 0)
	refused(t, 404, 3, res, err)
	res, err = cut("absent", 0, 0)
	refused(t, 404, 3, res, err)
	if next := produce(); next != 3 {
		t.Fatal("offsets were reused", next)
	}
}

func TestEventStreamsAccess(t *testing.T) {
	admin := token(t, "admin-key")
	guid, other := newTopics(t, admin, "mine"), newTopics(t, admin, "other")
	sid := call(t, "POST", "/v1/serviceids/", admin, "", map[string]any{"account_id": account, "name": "app"})
	me := sid["iam_id"].(string)
	key := call(t, "POST", "/v1/apikeys", admin, "",
		map[string]any{"name": "app", "iam_id": me, "account_id": account})["apikey"].(string)
	reader := newRestricted(t, admin)
	allow(t, admin, restricted{id: me}, "Manager", map[string]string{"serviceName": "messagehub", "serviceInstance": guid})

	basic, err := core.NewBasicAuthenticator("token", key)
	if err != nil {
		t.Fatal(err)
	}
	header := topicsClient(t, &core.NoAuthAuthenticator{}, guid)
	header.Service.DefaultHeaders.Set("X-Auth-Token", key)
	for how, c := range map[string]*es.AdminrestV1{
		"token": topicsClient(t, bearer(token(t, key)), guid), "key": topicsClient(t, bearer(key), guid),
		"basic": topicsClient(t, basic, guid), "header": header,
	} {
		res, err := c.CreateTopic(c.NewCreateTopicOptions().SetName("by-" + how))
		ok(t, res, err)
	}
	elsewhere := topicsClient(t, basic, other)
	res, err := elsewhere.CreateTopic(elsewhere.NewCreateTopicOptions().SetName("no"))
	refused(t, 403, 0, res, err)

	allow(t, admin, reader, "Reader", map[string]string{"serviceName": "messagehub", "serviceInstance": guid})
	c := topicsClient(t, bearer(reader.token), guid)
	_, res, err = c.GetTopic(c.NewGetTopicOptions("by-key"))
	ok(t, res, err)
	res, err = c.DeleteTopic(c.NewDeleteTopicOptions("by-key"))
	refused(t, 403, 0, res, err)

	denyOutside(t, admin, map[string]string{"serviceName": "messagehub", "serviceInstance": guid})
	_, res, err = c.GetTopic(c.NewGetTopicOptions("by-key"))
	refused(t, 403, 0, res, err)
}
