package ibm

import (
	"testing"

	ac "github.com/IBM/appconfiguration-go-admin-sdk/appconfigurationv1"
	"github.com/IBM/go-sdk-core/v5/core"
)

const guid = "00000000-0000-4000-8000-0000000000a1"

func configuration(t *testing.T, tok, instance string) *ac.AppConfigurationV1 {
	t.Helper()
	c, err := ac.NewAppConfigurationV1(&ac.AppConfigurationV1Options{
		URL: base(t) + "/apprapp/feature/v1/instances/" + instance, Authenticator: bearer(tok)})
	if err != nil {
		t.Fatal(err)
	}
	return c
}

var s, i, b = core.StringPtr, core.Int64Ptr, core.BoolPtr

func TestConfigurationGroups(t *testing.T) {
	c := configuration(t, token(t, "admin-key"), guid)

	// An instance starts with the dev environment.
	env, res, err := c.GetEnvironment(c.NewGetEnvironmentOptions("dev"))
	ok(t, res, err)
	if *env.EnvironmentID != "dev" || env.CreatedTime == nil || *env.Href == "" {
		t.Fatal(env)
	}
	made, res, err := c.CreateEnvironment(c.NewCreateEnvironmentOptions("Prod", "prod").SetDescription("live").SetColorCode("#000000"))
	ok(t, res, err)
	if res.StatusCode != 201 || *made.Description != "live" {
		t.Fatal(res.StatusCode, made)
	}
	_, res, err = c.CreateEnvironment(c.NewCreateEnvironmentOptions("Prod", "prod"))
	want(t, 409, res, err)
	_, res, err = c.CreateEnvironment(c.NewCreateEnvironmentOptions("Bad", "not valid"))
	want(t, 400, res, err)
	up, res, err := c.UpdateEnvironment(c.NewUpdateEnvironmentOptions("prod").SetName("Production").SetTags("x"))
	ok(t, res, err)
	if *up.Name != "Production" || *up.Description != "live" {
		t.Fatal(up)
	}
	envs, res, err := c.ListEnvironments(c.NewListEnvironmentsOptions().SetSort("id"))
	ok(t, res, err)
	if *envs.TotalCount != 2 || *envs.Environments[0].EnvironmentID != "dev" || *envs.Environments[1].Name != "Production" {
		t.Fatal(envs)
	}
	_, res, err = c.ListEnvironments(c.NewListEnvironmentsOptions().SetSort("colour"))
	want(t, 400, res, err)

	for _, id := range []string{"web", "mobile", "api"} {
		_, res, err = c.CreateCollection(c.NewCreateCollectionOptions(id+" app", id).SetTags("team"))
		ok(t, res, err)
	}
	// The pager follows the links; the default order is by name.
	pager, err := c.NewCollectionsPager(c.NewListCollectionsOptions().SetLimit(2).SetTags("team"))
	if err != nil {
		t.Fatal(err)
	}
	all, err := pager.GetAll()
	if err != nil || len(all) != 3 || *all[0].CollectionID != "api" || *all[2].CollectionID != "web" {
		t.Fatal(err, all)
	}
	first, res, err := c.ListCollections(c.NewListCollectionsOptions().SetLimit(1).SetSearch("app"))
	ok(t, res, err)
	if *first.TotalCount != 3 || first.Next == nil || *first.Next.Href == "" || first.Previous != nil {
		t.Fatal(first)
	}
	_, res, err = c.ListCollections(c.NewListCollectionsOptions().SetOffset(-1))
	want(t, 400, res, err)
	col, res, err := c.UpdateCollection(c.NewUpdateCollectionOptions("web").SetDescription("site"))
	ok(t, res, err)
	got, res, err := c.GetCollection(c.NewGetCollectionOptions("web"))
	ok(t, res, err)
	if *col.Description != "site" || *got.Description != "site" || *got.Name != "web app" {
		t.Fatal(got)
	}
	_, res, err = c.GetCollection(c.NewGetCollectionOptions("none"))
	want(t, 404, res, err)

	rule := func(op string) []ac.Rule {
		return []ac.Rule{{AttributeName: s("plan"), Operator: s(op), Values: []string{"beta"}}}
	}
	_, res, err = c.CreateSegment(c.NewCreateSegmentOptions("Beta", "beta", rule("resembles")))
	want(t, 400, res, err)
	seg, res, err := c.CreateSegment(c.NewCreateSegmentOptions("Beta", "beta", rule("is")))
	ok(t, res, err)
	if *seg.Rules[0].Operator != "is" {
		t.Fatal(seg)
	}
	_, res, err = c.CreateSegment(c.NewCreateSegmentOptions("Beta", "beta", rule("is")))
	want(t, 409, res, err)
	_, res, err = c.UpdateSegment(c.NewUpdateSegmentOptions("beta").SetRules(rule("resembles")))
	want(t, 400, res, err)
	_, res, err = c.UpdateSegment(c.NewUpdateSegmentOptions("beta").SetRules(rule("startsWith")).SetName("Early"))
	ok(t, res, err)
	one, res, err := c.GetSegment(c.NewGetSegmentOptions("beta"))
	ok(t, res, err)
	segs, res, err := c.ListSegments(c.NewListSegmentsOptions())
	ok(t, res, err)
	if *one.Name != "Early" || *one.Rules[0].Operator != "startsWith" || *segs.TotalCount != 1 {
		t.Fatal(one, segs)
	}

	_, res, err = c.DeleteSegment(c.NewDeleteSegmentOptions("beta"))
	ok(t, res, err)
	if res.StatusCode != 204 {
		t.Fatal(res.StatusCode)
	}
	_, res, err = c.GetSegment(c.NewGetSegmentOptions("beta"))
	want(t, 404, res, err)
	_, res, err = c.DeleteCollection(c.NewDeleteCollectionOptions("api"))
	ok(t, res, err)
	_, res, err = c.DeleteCollection(c.NewDeleteCollectionOptions("api"))
	want(t, 404, res, err)
	_, res, err = c.DeleteEnvironment(c.NewDeleteEnvironmentOptions("prod"))
	ok(t, res, err)
	_, res, err = c.GetEnvironment(c.NewGetEnvironmentOptions("prod"))
	want(t, 404, res, err)
}

func TestConfigurationFeaturesAndProperties(t *testing.T) {
	c := configuration(t, token(t, "admin-key"), guid)
	_, res, err := c.CreateEnvironment(c.NewCreateEnvironmentOptions("Prod", "prod"))
	ok(t, res, err)
	_, res, err = c.CreateCollection(c.NewCreateCollectionOptions("Web", "web"))
	ok(t, res, err)
	for _, id := range []string{"beta", "staff"} {
		_, res, err = c.CreateSegment(c.NewCreateSegmentOptions(id, id,
			[]ac.Rule{{AttributeName: s("plan"), Operator: s("is"), Values: []string{id}}}))
		ok(t, res, err)
	}
	web := []ac.CollectionRef{{CollectionID: s("web")}}
	rules := func(segment, value string) []ac.FeatureSegmentRule {
		return []ac.FeatureSegmentRule{{Rules: []ac.TargetSegments{{Segments: []string{segment}}}, Value: value, Order: i(1)}}
	}

	create := c.NewCreateFeatureOptions("dev", "Dark", "dark", "STRING", "on", "off").
		SetEnabled(true).SetCollections(web).SetSegmentRules(rules("beta", "beta-on")).SetRolloutPercentage(40)
	f, res, err := c.CreateFeature(create)
	ok(t, res, err)
	if res.StatusCode != 201 || *f.Format != "TEXT" || *f.RolloutPercentage != 40 || !*f.SegmentExists {
		t.Fatal(f)
	}
	_, res, err = c.CreateFeature(create)
	want(t, 409, res, err)
	_, res, err = c.CreateFeature(c.NewCreateFeatureOptions("dev", "n", "n", "NUMERIC", "one", 2))
	want(t, 400, res, err)
	_, res, err = c.CreateFeature(c.NewCreateFeatureOptions("dev", "n", "n", "BOOLEAN", true, false).SetRolloutPercentage(150))
	want(t, 400, res, err)
	_, res, err = c.CreateFeature(c.NewCreateFeatureOptions("dev", "n", "n", "BOOLEAN", true, false).SetRolloutType("PROGRESSIVE"))
	want(t, 400, res, err)
	_, res, err = c.CreateFeature(c.NewCreateFeatureOptions("dev", "n", "n", "BOOLEAN", true, false).
		SetCollections([]ac.CollectionRef{{CollectionID: s("ghost")}}))
	want(t, 404, res, err)
	_, res, err = c.CreateFeature(c.NewCreateFeatureOptions("dev", "Audit", "audit", "BOOLEAN", true, false))
	ok(t, res, err)

	get := func(env string) *ac.Feature {
		f, res, err := c.GetFeature(c.NewGetFeatureOptions(env, "dark").SetInclude([]string{"collections"}))
		ok(t, res, err)
		return f
	}
	// Every environment has the feature, switched off outside the one it was made in.
	if prod := get("prod"); *prod.Enabled || !*get("dev").Enabled || *prod.Collections[0].Name != "Web" {
		t.Fatal(prod)
	}
	_, res, err = c.ToggleFeature(c.NewToggleFeatureOptions("prod", "dark", true))
	ok(t, res, err)
	if !*get("prod").Enabled {
		t.Fatal("not toggled")
	}
	_, res, err = c.UpdateFeature(c.NewUpdateFeatureOptions("dev", "dark").SetName("Dark mode").SetEnabledValue("dim"))
	ok(t, res, err)
	if *get("prod").Name != "Dark mode" || get("prod").EnabledValue != "on" || get("dev").EnabledValue != "dim" {
		t.Fatal(get("dev"), get("prod"))
	}
	_, res, err = c.UpdateFeature(c.NewUpdateFeatureOptions("dev", "dark").SetEnabledValue(5))
	want(t, 400, res, err)
	_, res, err = c.UpdateFeatureValues(c.NewUpdateFeatureValuesOptions("dev", "dark").
		SetDisabledValue("light").SetRolloutPercentage(70).SetSegmentRules(rules("staff", "staff-on")))
	ok(t, res, err)
	if d := get("dev"); d.DisabledValue != "light" || *d.RolloutPercentage != 70 || d.SegmentRules[0].Value != "staff-on" || !*d.Enabled {
		t.Fatal(d)
	}
	_, res, err = c.UpdateFeatureValues(c.NewUpdateFeatureValuesOptions("dev", "dark").SetRolloutPercentage(101))
	want(t, 400, res, err)

	list := func(o *ac.ListFeaturesOptions) []string {
		l, res, err := c.ListFeatures(o)
		ok(t, res, err)
		var ids []string
		for _, f := range l.Features {
			ids = append(ids, *f.FeatureID)
		}
		return ids
	}
	if got := list(c.NewListFeaturesOptions("dev")); len(got) != 2 || got[0] != "audit" || got[1] != "dark" {
		t.Fatal(got)
	}
	for _, o := range []*ac.ListFeaturesOptions{
		c.NewListFeaturesOptions("dev").SetCollections([]string{"web"}),
		c.NewListFeaturesOptions("dev").SetSegments([]string{"beta", "staff"}),
		c.NewListFeaturesOptions("dev").SetSearch("mode"),
	} {
		if got := list(o); len(got) != 1 || got[0] != "dark" {
			t.Fatal(got)
		}
	}
	collections, res, err := c.ListCollections(c.NewListCollectionsOptions().SetFeatures([]string{"audit"}))
	ok(t, res, err)
	if *collections.TotalCount != 0 {
		t.Fatal(collections)
	}
	col, res, err := c.GetCollection(c.NewGetCollectionOptions("web").SetExpand(true).SetInclude([]string{"features"}))
	ok(t, res, err)
	if *col.FeaturesCount != 1 || *col.Features[0].FeatureID != "dark" {
		t.Fatal(col)
	}
	_, res, err = c.DeleteSegment(c.NewDeleteSegmentOptions("staff"))
	want(t, 400, res, err)

	p, res, err := c.CreateProperty(c.NewCreatePropertyOptions("dev", "Rps", "rps", "NUMERIC", 10).SetCollections(web))
	ok(t, res, err)
	if p.Value != float64(10) {
		t.Fatal(p)
	}
	_, res, err = c.CreateProperty(c.NewCreatePropertyOptions("dev", "Rps", "rps", "NUMERIC", 10))
	want(t, 409, res, err)
	property := func(env string) *ac.Property {
		p, res, err := c.GetProperty(c.NewGetPropertyOptions(env, "rps"))
		ok(t, res, err)
		return p
	}
	_, res, err = c.UpdateProperty(c.NewUpdatePropertyOptions("dev", "rps").SetName("Rate").SetValue(20))
	ok(t, res, err)
	_, res, err = c.UpdatePropertyValues(c.NewUpdatePropertyValuesOptions("prod", "rps").SetValue(30))
	ok(t, res, err)
	if property("dev").Value != float64(20) || property("prod").Value != float64(30) || *property("prod").Name != "Rate" {
		t.Fatal(property("dev"), property("prod"))
	}
	_, res, err = c.UpdatePropertyValues(c.NewUpdatePropertyValuesOptions("prod", "rps").SetValue("many"))
	want(t, 400, res, err)
	props, res, err := c.ListProperties(c.NewListPropertiesOptions("prod"))
	ok(t, res, err)
	if *props.TotalCount != 1 || *props.Properties[0].PropertyID != "rps" {
		t.Fatal(props)
	}
	_, res, err = c.ListProperties(c.NewListPropertiesOptions("qa"))
	want(t, 404, res, err)

	_, res, err = c.DeleteProperty(c.NewDeletePropertyOptions("dev", "rps"))
	ok(t, res, err)
	_, res, err = c.GetProperty(c.NewGetPropertyOptions("prod", "rps"))
	want(t, 404, res, err)
	_, res, err = c.DeleteFeature(c.NewDeleteFeatureOptions("dev", "dark"))
	ok(t, res, err)
	_, res, err = c.GetFeature(c.NewGetFeatureOptions("prod", "dark"))
	want(t, 404, res, err)
}

// Policies pick out one instance, and within it one environment, feature or property.
func TestConfigurationAccess(t *testing.T) {
	admin := token(t, "admin-key")
	const other = "00000000-0000-4000-8000-0000000000b2"
	for _, id := range []string{guid, other} {
		c := configuration(t, admin, id)
		_, res, err := c.CreateFeature(c.NewCreateFeatureOptions("dev", "One", "one", "BOOLEAN", true, false))
		ok(t, res, err)
		_, res, err = c.CreateFeature(c.NewCreateFeatureOptions("dev", "Two", "two", "BOOLEAN", true, false))
		ok(t, res, err)
		_, res, err = c.CreateProperty(c.NewCreatePropertyOptions("dev", "Rps", "rps", "NUMERIC", 1))
		ok(t, res, err)
	}
	who := newRestricted(t, admin)
	on := map[string]string{"serviceName": "apprapp", "serviceInstance": guid}
	allow(t, admin, who, "Viewer", on)
	for resource, kind := range map[string]string{"one": "feature", "rps": "property"} {
		allow(t, admin, who, "Editor", map[string]string{
			"serviceName": "apprapp", "serviceInstance": guid, "resourceType": kind, "resource": resource})
	}
	mine, theirs := configuration(t, who.token, guid), configuration(t, who.token, other)
	_, res, err := mine.ListFeatures(mine.NewListFeaturesOptions("dev"))
	ok(t, res, err)
	_, res, err = theirs.ListFeatures(theirs.NewListFeaturesOptions("dev"))
	want(t, 403, res, err)
	_, res, err = mine.ToggleFeature(mine.NewToggleFeatureOptions("dev", "one", true))
	ok(t, res, err)
	_, res, err = mine.ToggleFeature(mine.NewToggleFeatureOptions("dev", "two", true))
	want(t, 403, res, err)
	_, res, err = theirs.ToggleFeature(theirs.NewToggleFeatureOptions("dev", "one", true))
	want(t, 403, res, err)
	_, res, err = mine.UpdatePropertyValues(mine.NewUpdatePropertyValuesOptions("dev", "rps").SetValue(2))
	ok(t, res, err)
	_, res, err = mine.CreateCollection(mine.NewCreateCollectionOptions("Web", "web"))
	want(t, 403, res, err)

	denyOutside(t, admin, on)
	_, res, err = mine.GetFeature(mine.NewGetFeatureOptions("dev", "one"))
	want(t, 403, res, err)
}
