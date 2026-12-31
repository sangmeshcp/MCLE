package upgrade

import (
	"testing"

	"github.com/sangmeshcp/MCLE/integrations/go/mcletf"
)

// What upgrading the module from v1 to v2 is allowed to do, per cloud.
var upgrades = map[string]mcletf.Changes{
	"aws": {
		"module.app.aws_sqs_queue.jobs":     mcletf.Update,
		"module.app.aws_sns_topic.events":   mcletf.Replace,
		"module.app.aws_ssm_parameter.mode": mcletf.Delete,
		"module.app.aws_sqs_queue.failed":   mcletf.Create,
	},
	"azure": {
		"module.app.azurerm_virtual_network.app":        mcletf.Update,
		"module.app.azurerm_network_security_group.app": mcletf.Replace,
		"module.app.azurerm_route_table.app":            mcletf.Delete,
		"module.app.azurerm_user_assigned_identity.app": mcletf.Create,
	},
	"gcp": {
		"module.app.google_pubsub_topic.jobs":   mcletf.Update,
		"module.app.google_service_account.app": mcletf.Replace,
		"module.app.google_pubsub_topic.legacy": mcletf.Delete,
		"module.app.google_pubsub_topic.failed": mcletf.Create,
	},
	"oci": {
		"module.app.oci_ons_notification_topic.events": mcletf.Update,
		"module.app.oci_core_vcn.app":                  mcletf.Replace,
		"module.app.oci_ons_notification_topic.legacy": mcletf.Delete,
		"module.app.oci_ons_notification_topic.failed": mcletf.Create,
	},
	"ibm": {
		"module.app.ibm_iam_access_group.app":  mcletf.Update,
		"module.app.ibm_is_ssh_key.deploy":     mcletf.Replace,
		"module.app.ibm_iam_service_id.legacy": mcletf.Delete,
		"module.app.ibm_iam_service_id.worker": mcletf.Create,
	},
}

func TestUpgrade(t *testing.T) {
	for cloud, want := range upgrades {
		t.Run(cloud, func(t *testing.T) {
			mcletf.ModuleUpgrade{
				Root:    cloud,
				From:    cloud + "/v1",
				To:      cloud + "/v2",
				Want:    want,
				Options: []mcletf.Option{mcletf.WithArgs("--strict=L2")},
			}.Run(t)
		})
	}
}
