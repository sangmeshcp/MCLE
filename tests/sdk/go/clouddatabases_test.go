package ibm

import (
	"strings"
	"testing"

	db "github.com/IBM/cloud-databases-go-sdk/clouddatabasesv5"
	"github.com/IBM/go-sdk-core/v5/core"
)

func databases(t *testing.T, tok string) *db.CloudDatabasesV5 {
	t.Helper()
	c, err := db.NewCloudDatabasesV5(&db.CloudDatabasesV5Options{URL: base(t) + "/v5/ibm", Authenticator: bearer(tok)})
	if err != nil {
		t.Fatal(err)
	}
	c.SetDefaultHeaders(map[string][]string{"Host": {"api.us-south.databases.cloud.ibm.com"}})
	return c
}

func deployment(t *testing.T, admin, name, service string, extra map[string]any) string {
	t.Helper()
	return instance(t, admin, name, service+"-standard", extra)["crn"].(string)
}

const password = "a-long-password-123"

func TestDatabasesDeploymentAndUsers(t *testing.T) {
	admin := token(t, "admin-key")
	c := databases(t, admin)
	id := deployment(t, admin, "pg", "databases-for-postgresql", map[string]any{"parameters": map[string]any{"version": "15"}})

	deployables, res, err := c.ListDeployables(c.NewListDeployablesOptions())
	ok(t, res, err)
	kinds := map[string]bool{}
	for _, d := range deployables.Deployables {
		kinds[*d.Type] = len(d.Versions) > 0
	}
	if !kinds["postgresql"] || !kinds["redis"] || !kinds["rabbitmq"] {
		t.Fatal(kinds)
	}
	regions, res, err := c.ListRegions(c.NewListRegionsOptions())
	ok(t, res, err)
	if !strings.Contains(strings.Join(regions.Regions, " "), "eu-de") {
		t.Fatal(regions.Regions)
	}
	info, res, err := c.GetDeploymentInfo(c.NewGetDeploymentInfoOptions(id))
	ok(t, res, err)
	d := info.Deployment
	if *d.ID != id || *d.Type != "postgresql" || *d.Version != "15" || d.AdminUsernames["database"] != "admin" {
		t.Fatal(*d.ID, *d.Type, *d.Version, d.AdminUsernames)
	}
	_, res, err = c.GetDeploymentInfo(c.NewGetDeploymentInfoOptions("nope"))
	want(t, 404, res, err)

	user := func(name, pw string) *db.CreateDatabaseUserOptions {
		return c.NewCreateDatabaseUserOptions(id, "database").SetUser(&db.UserDatabaseUser{
			Username: core.StringPtr(name), Password: core.StringPtr(pw)})
	}
	_, res, err = c.CreateDatabaseUser(user("app", "short-1"))
	want(t, 400, res, err)
	_, res, err = c.CreateDatabaseUser(user("app", "letters-only-password"))
	want(t, 400, res, err)
	_, res, err = c.CreateDatabaseUser(c.NewCreateDatabaseUserOptions(id, "nobody").SetUser(&db.UserDatabaseUser{
		Username: core.StringPtr("app"), Password: core.StringPtr(password)}))
	want(t, 400, res, err)
	made, res, err := c.CreateDatabaseUser(user("app", password))
	ok(t, res, err)
	if res.StatusCode != 202 || *made.Task.Status != "completed" || *made.Task.DeploymentID != id {
		t.Fatal(res.StatusCode, made.Task)
	}
	_, res, err = c.CreateDatabaseUser(user("app", password))
	want(t, 409, res, err)

	task, res, err := c.GetTask(c.NewGetTaskOptions(*made.Task.ID))
	ok(t, res, err)
	if *task.Task.ID != *made.Task.ID || *task.Task.ProgressPercent != 100 || task.Task.CreatedAt == nil {
		t.Fatal(task.Task)
	}
	_, res, err = c.GetTask(c.NewGetTaskOptions("missing"))
	want(t, 404, res, err)

	change := func(name, pw string) *db.UpdateUserOptions {
		return c.NewUpdateUserOptions(id, "database", name).SetUser(&db.UserUpdatePasswordSetting{Password: core.StringPtr(pw)})
	}
	_, res, err = c.UpdateUser(change("app", "short-1"))
	want(t, 400, res, err)
	_, res, err = c.UpdateUser(change("ghost", password))
	want(t, 404, res, err)
	_, res, err = c.UpdateUser(change("app", "another-password-456"))
	ok(t, res, err)

	conn, res, err := c.GetConnection(c.NewGetConnectionOptions(id, "database", "app", "public"))
	ok(t, res, err)
	pg := conn.Connection.(*db.Connection).Postgres
	if *pg.Authentication.Username != "app" || *pg.Database != "ibmclouddb" || len(pg.Hosts) != 1 ||
		!strings.Contains(pg.Composed[0], "$PASSWORD") {
		t.Fatal(pg.Composed)
	}
	full, res, err := c.CompleteConnection(c.NewCompleteConnectionOptions(id, "database", "app", "public").SetPassword(password))
	ok(t, res, err)
	if got := full.Connection.(*db.Connection).Postgres.Composed[0]; !strings.HasPrefix(got, "postgres://app:"+password+"@") {
		t.Fatal(got)
	}
	_, res, err = c.GetConnection(c.NewGetConnectionOptions(id, "database", "app", "sideways"))
	want(t, 400, res, err)
	_, res, err = c.GetConnection(c.NewGetConnectionOptions(id, "database", "ghost", "public"))
	want(t, 404, res, err)
	private := deployment(t, admin, "private", "databases-for-postgresql",
		map[string]any{"parameters": map[string]any{"service-endpoints": "private"}})
	_, res, err = c.GetConnection(c.NewGetConnectionOptions(private, "database", "admin", "public"))
	want(t, 400, res, err)
	_, res, err = c.GetConnection(c.NewGetConnectionOptions(private, "database", "admin", "private"))
	ok(t, res, err)

	_, res, err = c.DeleteDatabaseUser(c.NewDeleteDatabaseUserOptions(id, "database", "admin"))
	want(t, 400, res, err)
	gone, res, err := c.DeleteDatabaseUser(c.NewDeleteDatabaseUserOptions(id, "database", "app"))
	ok(t, res, err)
	if *gone.Task.DeploymentID != id {
		t.Fatal(gone.Task)
	}
	_, res, err = c.DeleteDatabaseUser(c.NewDeleteDatabaseUserOptions(id, "database", "app"))
	want(t, 404, res, err)
}

// Each kind of deployment answers with its own connection type.
func TestDatabasesConnectionKinds(t *testing.T) {
	admin := token(t, "admin-key")
	c := databases(t, admin)
	for service, scheme := range map[string]string{
		"databases-for-mysql": "mysql", "databases-for-redis": "redis", "databases-for-mongodb": "mongodb",
		"databases-for-elasticsearch": "https", "messages-for-rabbitmq": "amqps",
	} {
		id := deployment(t, admin, service, service, nil)
		conn, res, err := c.GetConnection(c.NewGetConnectionOptions(id, "database", "admin", "public"))
		ok(t, res, err)
		all := conn.Connection.(*db.Connection)
		var got *string
		switch service {
		case "databases-for-mysql":
			got = all.Mysql.Scheme
		case "databases-for-redis":
			got = all.Rediss.Scheme
		case "databases-for-mongodb":
			got = all.Mongodb.Scheme
		case "databases-for-elasticsearch":
			got = all.HTTPS.Scheme
		default:
			got = all.Amqps.Scheme
		}
		if got == nil || *got != scheme || all.Postgres != nil {
			t.Fatal(service, got)
		}
	}
}

func TestDatabasesScalingAndNetwork(t *testing.T) {
	admin := token(t, "admin-key")
	c := databases(t, admin)
	id := deployment(t, admin, "pg", "databases-for-postgresql", nil)

	group := func() db.Group {
		g, res, err := c.ListDeploymentScalingGroups(c.NewListDeploymentScalingGroupsOptions(id))
		ok(t, res, err)
		return g.Groups[0]
	}
	if g := group(); *g.ID != "member" || *g.Members.AllocationCount != 2 || *g.Memory.AllocationMb != 8192 {
		t.Fatal(*g.ID)
	}
	defaults, res, err := c.GetDefaultScalingGroups(c.NewGetDefaultScalingGroupsOptions("mysql"))
	ok(t, res, err)
	if *defaults.Groups[0].Count != 3 {
		t.Fatal(*defaults.Groups[0].Count)
	}
	_, res, err = c.GetDefaultScalingGroups(c.NewGetDefaultScalingGroupsOptions("dbase"))
	want(t, 404, res, err)

	scale := func(g string, s *db.GroupScaling) *db.SetDeploymentScalingGroupOptions {
		return c.NewSetDeploymentScalingGroupOptions(id, g).SetGroup(s)
	}
	memory := func(mb int64) *db.GroupScaling {
		return &db.GroupScaling{Memory: &db.GroupScalingMemory{AllocationMb: core.Int64Ptr(mb)}}
	}
	for _, bad := range []*db.GroupScaling{
		memory(1024), memory(1 << 40), memory(8193),
		{Disk: &db.GroupScalingDisk{AllocationMb: core.Int64Ptr(5120)}},
	} {
		_, res, err = c.SetDeploymentScalingGroup(scale("member", bad))
		want(t, 400, res, err)
	}
	_, res, err = c.SetDeploymentScalingGroup(scale("nope", memory(12288)))
	want(t, 404, res, err)
	_, res, err = c.SetDeploymentScalingGroup(scale("member", &db.GroupScaling{
		Memory:  &db.GroupScalingMemory{AllocationMb: core.Int64Ptr(12288)},
		Members: &db.GroupScalingMembers{AllocationCount: core.Int64Ptr(3)}}))
	ok(t, res, err)
	if g := group(); *g.Memory.AllocationMb != 12288 || *g.Count != 3 || *g.Disk.AllocationMb != 10240 {
		t.Fatal(*g.Memory.AllocationMb, *g.Count)
	}

	configured, res, err := c.UpdateDatabaseConfiguration(c.NewUpdateDatabaseConfigurationOptions(id).
		SetConfiguration(&db.ConfigurationRedisConfiguration{Appendonly: core.StringPtr("yes")}))
	ok(t, res, err)
	if res.StatusCode != 202 || *configured.Task.DeploymentID != id {
		t.Fatal(res.StatusCode, configured.Task)
	}
	_, res, err = c.UpdateDatabaseConfiguration(c.NewUpdateDatabaseConfigurationOptions(id))
	want(t, 400, res, err)

	disk := &db.AutoscalingSetGroupAutoscalingAutoscalingDiskGroup{Disk: &db.AutoscalingDiskGroupDisk{
		Scalers: &db.AutoscalingDiskGroupDiskScalers{Capacity: &db.AutoscalingDiskGroupDiskScalersCapacity{Enabled: core.BoolPtr(true)}}}}
	_, res, err = c.SetAutoscalingConditions(c.NewSetAutoscalingConditionsOptions(id, "member", disk))
	ok(t, res, err)
	auto, res, err := c.GetAutoscalingConditions(c.NewGetAutoscalingConditionsOptions(id, "member"))
	ok(t, res, err)
	capacity := auto.Autoscaling.Disk.Scalers.Capacity
	if !*capacity.Enabled || *capacity.FreeSpaceLessThanPercent != 10 {
		t.Fatal(capacity)
	}
	_, res, err = c.SetAutoscalingConditions(c.NewSetAutoscalingConditionsOptions(id, "member",
		&db.AutoscalingSetGroupAutoscalingAutoscalingCPUGroup{CPU: &db.AutoscalingCPUGroupCPU{
			Scalers: map[string]interface{}{"x": 1}}}))
	want(t, 400, res, err)
	_, res, err = c.GetAutoscalingConditions(c.NewGetAutoscalingConditionsOptions(id, "nope"))
	want(t, 404, res, err)
	_, res, err = c.SetAutoscalingConditions(c.NewSetAutoscalingConditionsOptions(id, "nope", disk))
	want(t, 404, res, err)

	entry := func(a string) *db.AllowlistEntry {
		return &db.AllowlistEntry{Address: core.StringPtr(a), Description: core.StringPtr("vpc")}
	}
	list := func() ([]db.AllowlistEntry, string) {
		l, res, err := c.GetAllowlist(c.NewGetAllowlistOptions(id))
		ok(t, res, err)
		return l.IPAddresses, res.Headers.Get("ETag")
	}
	add := c.NewAddAllowlistEntryOptions(id).SetIPAddress(entry("10.0.0.0/8"))
	_, res, err = c.AddAllowlistEntry(add)
	ok(t, res, err)
	_, res, err = c.AddAllowlistEntry(add)
	want(t, 400, res, err)
	_, res, err = c.AddAllowlistEntry(c.NewAddAllowlistEntryOptions(id).SetIPAddress(entry("10.0.0.0/40")))
	want(t, 400, res, err)
	got, etag := list()
	if len(got) != 1 || *got[0].Address != "10.0.0.0/8" || etag == "" {
		t.Fatal(got, etag)
	}
	replace := c.NewSetAllowlistOptions(id).SetIPAddresses([]db.AllowlistEntry{*entry("192.0.2.1"), *entry("2001:db8::/32")})
	_, res, err = c.SetAllowlist(replace.SetIfMatch(`"stale"`))
	want(t, 412, res, err)
	_, res, err = c.SetAllowlist(replace.SetIfMatch(etag))
	ok(t, res, err)
	_, res, err = c.SetAllowlist(c.NewSetAllowlistOptions(id).SetIPAddresses([]db.AllowlistEntry{*entry("nonsense")}))
	want(t, 400, res, err)
	_, res, err = c.DeleteAllowlistEntry(c.NewDeleteAllowlistEntryOptions(id, "2001:db8::/32"))
	ok(t, res, err)
	_, res, err = c.DeleteAllowlistEntry(c.NewDeleteAllowlistEntryOptions(id, "2001:db8::/32"))
	want(t, 404, res, err)
	if got, _ := list(); len(got) != 1 || *got[0].Address != "192.0.2.1" {
		t.Fatal(got)
	}
}

func TestDatabasesBackupsAndTasks(t *testing.T) {
	admin := token(t, "admin-key")
	c := databases(t, admin)
	id := deployment(t, admin, "pg", "databases-for-postgresql", nil)
	other := deployment(t, admin, "other", "databases-for-redis", nil)

	started, res, err := c.StartOndemandBackup(c.NewStartOndemandBackupOptions(id))
	ok(t, res, err)
	backups, res, err := c.ListDeploymentBackups(c.NewListDeploymentBackupsOptions(id))
	ok(t, res, err)
	if len(backups.Backups) != 1 || *backups.Backups[0].Type != "on_demand" || *backups.Backups[0].DeploymentID != id {
		t.Fatal(backups.Backups)
	}
	one, res, err := c.GetBackupInfo(c.NewGetBackupInfoOptions(*backups.Backups[0].ID))
	ok(t, res, err)
	if *one.Backup.ID != *backups.Backups[0].ID || *one.Backup.Status != "completed" {
		t.Fatal(one.Backup)
	}
	_, res, err = c.GetBackupInfo(c.NewGetBackupInfoOptions("missing"))
	want(t, 404, res, err)
	none, res, err := c.ListDeploymentBackups(c.NewListDeploymentBackupsOptions(other))
	ok(t, res, err)
	if len(none.Backups) != 0 {
		t.Fatal(none.Backups)
	}
	tasks, res, err := c.ListDeploymentTasks(c.NewListDeploymentTasksOptions(id))
	ok(t, res, err)
	if len(tasks.Tasks) != 1 || *tasks.Tasks[0].ID != *started.Task.ID {
		t.Fatal(tasks.Tasks)
	}
	remotes, res, err := c.ListRemotes(c.NewListRemotesOptions(id))
	ok(t, res, err)
	if *remotes.Remotes.Leader != "" || len(remotes.Remotes.Replicas) != 0 {
		t.Fatal(remotes.Remotes)
	}
	pitr, res, err := c.GetPitrData(c.NewGetPitrDataOptions(id))
	ok(t, res, err)
	if *pitr.PointInTimeRecoveryData.EarliestPointInTimeRecoveryTime == "" {
		t.Fatal(pitr)
	}
	_, res, err = c.GetPitrData(c.NewGetPitrDataOptions(other))
	want(t, 400, res, err)
}

// Policies name the deployment's own service and instance, and a request names it by CRN.
func TestDatabasesAccess(t *testing.T) {
	admin := token(t, "admin-key")
	a := instance(t, admin, "a", "databases-for-postgresql-standard", nil)
	b := instance(t, admin, "b", "databases-for-postgresql-standard", nil)
	ida, idb := a["crn"].(string), b["crn"].(string)
	root := databases(t, admin)
	backup, res, err := root.StartOndemandBackup(root.NewStartOndemandBackupOptions(ida))
	ok(t, res, err)
	sibling, res, err := root.StartOndemandBackup(root.NewStartOndemandBackupOptions(idb))
	ok(t, res, err)
	list, res, err := root.ListDeploymentBackups(root.NewListDeploymentBackupsOptions(ida))
	ok(t, res, err)

	who := newRestricted(t, admin)
	on := map[string]string{"serviceName": "databases-for-postgresql", "serviceInstance": a["guid"].(string)}
	allow(t, admin, who, "Viewer", on)
	c := databases(t, who.token)
	info, res, err := c.GetDeploymentInfo(c.NewGetDeploymentInfoOptions(ida))
	ok(t, res, err)
	if *info.Deployment.ID != ida {
		t.Fatal(*info.Deployment.ID)
	}
	_, res, err = c.GetConnection(c.NewGetConnectionOptions(ida, "database", "admin", "public"))
	ok(t, res, err)
	_, res, err = c.GetTask(c.NewGetTaskOptions(*backup.Task.ID))
	ok(t, res, err)
	_, res, err = c.GetBackupInfo(c.NewGetBackupInfoOptions(*list.Backups[0].ID))
	ok(t, res, err)
	_, res, err = c.GetDeploymentInfo(c.NewGetDeploymentInfoOptions(idb))
	want(t, 403, res, err)
	_, res, err = c.GetTask(c.NewGetTaskOptions(*sibling.Task.ID))
	want(t, 403, res, err)
	// A viewer changes nothing.
	configure := c.NewUpdateDatabaseConfigurationOptions(ida).
		SetConfiguration(&db.ConfigurationRedisConfiguration{Appendonly: core.StringPtr("yes")})
	_, res, err = c.UpdateDatabaseConfiguration(configure)
	want(t, 403, res, err)
	_, res, err = c.DeleteDatabaseUser(c.NewDeleteDatabaseUserOptions(ida, "database", "admin"))
	want(t, 403, res, err)
	_, res, err = c.StartOndemandBackup(c.NewStartOndemandBackupOptions(ida))
	want(t, 403, res, err)
	allow(t, admin, who, "Editor", on)
	_, res, err = c.StartOndemandBackup(c.NewStartOndemandBackupOptions(ida))
	ok(t, res, err)
	_, res, err = c.StartOndemandBackup(c.NewStartOndemandBackupOptions(idb))
	want(t, 403, res, err)

	denyOutside(t, admin, on)
	_, res, err = c.GetDeploymentInfo(c.NewGetDeploymentInfoOptions(ida))
	want(t, 403, res, err)
	_, res, err = c.GetBackupInfo(c.NewGetBackupInfoOptions(*list.Backups[0].ID))
	want(t, 403, res, err)
}
