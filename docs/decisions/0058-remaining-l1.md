# 0058: Operations of core services left at L1

L2 means the operation behaves like the real service and an official SDK test proves it. These
stay at L1:

| Operations | Why |
|---|---|
| `aws/rds` `DescribeDBParameters`, `DescribeDBClusterParameters` | Only parameters the user set are returned. AWS also returns the engine's whole catalogue, which MCLE does not have. |
| `azure/queue`, `azure/tables` `Service_GetStatistics` | Always answers that the secondary is live. MCLE has no secondary region and does not refuse the primary endpoint or accounts without read-access geo-redundancy. |
| `azure/loganalyticsdata` `Query_Get`, `Query_GetWithResourceId`, `Metadata_Get`, `Metadata_Post` | No current official client calls them; `azure-monitor-query` uses `POST /query`. |
| `azure/appinsightsdata` `Track_V2` | Accepts envelopes; the breeze protocol's per-item validation and partial success are not implemented. |
| `azure/arm` `Providers_Get`, `Providers_Register` | Every namespace is reported as registered. The real service answers `InvalidResourceNamespace` for unknown ones; MCLE's generic resource store accepts any namespace, so refusing it here would contradict it. |
| `azure/arm` `Metadata_Endpoints`, `Subscriptions_Get`, `Subscriptions_List` | One fixed subscription, and any id is accepted by `Get`. No client for subscriptions is in the test requirements. |
