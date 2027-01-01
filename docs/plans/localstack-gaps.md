# Missing operations, by LocalStack service page

Operations LocalStack marks Implemented (docs.localstack.cloud, read 2027-01-01) that MCLE does not have at L2.
`(L1)` is stored but without behaviour; `(new)` is not in our model of that service, or the service is new.

## account (new service) — 6

DeleteAlternateContact, GetAlternateContact, GetContactInformation, ListRegions, PutAlternateContact, PutContactInformation

## acm-pca (new service) — 17

CreateCertificateAuthority, DeleteCertificateAuthority, DeletePolicy, DescribeCertificateAuthority, GetCertificate, GetCertificateAuthorityCertificate, GetCertificateAuthorityCsr, GetPolicy, ImportCertificateAuthorityCertificate, IssueCertificate, ListCertificateAuthorities, ListTags, PutPolicy, RevokeCertificate, TagCertificateAuthority, UntagCertificateAuthority, UpdateCertificateAuthority

## acm — 2

ExportCertificate, ResendValidationEmail

## amplify (new service) — 20

CreateApp, CreateBackendEnvironment, CreateBranch, CreateWebhook, DeleteApp, DeleteBackendEnvironment, DeleteBranch, DeleteWebhook, GetApp, GetBackendEnvironment, GetBranch, GetWebhook, ListApps, ListBranches, ListTagsForResource, TagResource, UntagResource, UpdateApp, UpdateBranch, UpdateWebhook

## apigateway — 41

CreateDocumentationPart, CreateDocumentationVersion, DeleteClientCertificate, DeleteDocumentationPart, DeleteDocumentationVersion, DeleteGatewayResponse, GenerateClientCertificate, GetAccount, GetClientCertificate, GetClientCertificates, GetDocumentationPart, GetDocumentationParts, GetDocumentationVersion, GetDocumentationVersions, GetExport, GetGatewayResponse, GetGatewayResponses, GetUsage, ImportApiKeys, ImportDocumentationParts, ImportRestApi, PutGatewayResponse, PutRestApi, TestInvokeMethod, UpdateAccount, UpdateClientCertificate, UpdateDocumentationPart, UpdateDocumentationVersion, UpdateGatewayResponse, UpdateUsage, CreateIntegrationResponse, CreateRoutingRule, DeleteRouteRequestParameter, DeleteRoutingRule, ExportApi, GetIntegrationResponses, GetRoutingRule, ListRoutingRules, ImportApi, PutRoutingRule, ReimportApi

## appconfig — 2

GetConfiguration, ValidateConfiguration

## appsync (new service) — 61

AssociateApi, CreateApi, CreateApiCache, CreateApiKey, CreateChannelNamespace, CreateDataSource, CreateDomainName, CreateFunction, CreateGraphqlApi, CreateResolver, CreateType, DeleteApi, DeleteApiCache, DeleteApiKey, DeleteChannelNamespace, DeleteDataSource, DeleteDomainName, DeleteFunction, DeleteGraphqlApi, DeleteResolver, DeleteType, DisassociateApi, EvaluateCode, EvaluateMappingTemplate, FlushApiCache, GetApi, GetApiAssociation, GetApiCache, GetChannelNamespace, GetDataSource, GetDomainName, GetFunction, GetGraphqlApi, GetIntrospectionSchema, GetResolver, GetSchemaCreationStatus, GetType, ListApiKeys, ListApis, ListChannelNamespaces, ListDataSources, ListDomainNames, ListFunctions, ListGraphqlApis, ListResolvers, ListResolversByFunction, ListTagsForResource, ListTypes, StartSchemaCreation, TagResource, UntagResource, UpdateApi, UpdateApiCache, UpdateApiKey, UpdateChannelNamespace, UpdateDataSource, UpdateDomainName, UpdateFunction, UpdateGraphqlApi, UpdateResolver, UpdateType

## athena — 31

CreateDataCatalog (L1), CreateNamedQuery (L1), CreatePreparedStatement (L1), CreateWorkGroup (L1), DeleteDataCatalog (L1), DeleteNamedQuery (L1), DeletePreparedStatement (L1), DeleteWorkGroup (L1), GetDataCatalog (L1), GetDatabase (L1), GetNamedQuery (L1), GetPreparedStatement (L1), GetQueryExecution, GetQueryResults, GetTableMetadata (L1), GetWorkGroup (L1), ListDataCatalogs (L1), ListDatabases (L1), ListNamedQueries (L1), ListPreparedStatements (L1), ListQueryExecutions, ListTableMetadata (L1), ListTagsForResource (L1), ListWorkGroups (L1), StartQueryExecution, StopQueryExecution, TagResource (L1), UntagResource (L1), UpdateDataCatalog (L1), UpdatePreparedStatement (L1), UpdateWorkGroup (L1)

## autoscaling — 1

DescribeMetricCollectionTypes

## backup (new service) — 22

CreateBackupPlan, CreateBackupSelection, CreateBackupVault, DeleteBackupPlan, DeleteBackupSelection, DeleteBackupVault, DescribeBackupVault, DescribeRestoreJob, GetBackupPlan, GetBackupSelection, GetBackupVaultAccessPolicy, ListBackupPlans, ListBackupSelections, ListBackupVaults, ListRecoveryPointsByBackupVault, ListRecoveryPointsByResource, ListTags, PutBackupVaultAccessPolicy, StartRestoreJob, TagResource, UntagResource, UpdateBackupPlan

## batch (new service) — 32

CancelJob, CancelJobs, CreateComputeEnvironment, CreateConsumableResource, CreateJobQueue, CreateSchedulingPolicy, DeleteComputeEnvironment, DeleteConsumableResource, DeleteJobQueue, DeleteSchedulingPolicy, DeregisterJobDefinition, DescribeComputeEnvironments, DescribeConsumableResource, DescribeJobDefinitions, DescribeJobQueues, DescribeJobs, DescribeSchedulingPolicies, ListConsumableResources, ListJobs, ListJobsByConsumableResource, ListSchedulingPolicies, ListTagsForResource, RegisterJobDefinition, SubmitJob, TagResource, TerminateJob, TerminateJobs, UntagResource, UpdateComputeEnvironment, UpdateConsumableResource, UpdateJobQueue, UpdateSchedulingPolicy

## bedrock-agentcore (new service) — 34

BatchDeleteMemoryRecords, BatchUpdateMemoryRecords, CreateEvent, DeleteEvent, GetEvent, GetMemoryRecord, InvokeAgentRuntime, ListActors, ListEvents, ListMemoryRecords, ListSessions, RetrieveMemoryRecords, CreateAgentRuntime, CreateGateway, CreateGatewayTarget, CreateMemory, DeleteAgentRuntime, DeleteGateway, DeleteGatewayTarget, DeleteMemory, GetAgentRuntime, GetGateway, GetGatewayTarget, GetMemory, ListAgentRuntimes, ListGatewayTargets, ListGateways, ListMemories, ListTagsForResource, TagResource, UntagResource, UpdateGateway, UpdateGatewayTarget, UpdateMemory

## bedrock — 5

CreateModelInvocationJob, GetModelInvocationJob, ListModelInvocationJobs, StopModelInvocationJob, InvokeModelWithBidirectionalStream

## ce (new service) — 17

CreateAnomalyMonitor, CreateAnomalySubscription, CreateCostCategoryDefinition, DeleteAnomalyMonitor, DeleteAnomalySubscription, DeleteCostCategoryDefinition, DescribeCostCategoryDefinition, GetAnomalyMonitors, GetAnomalySubscriptions, GetCostAndUsage, ListCostCategoryDefinitions, ListTagsForResource, TagResource, UntagResource, UpdateAnomalyMonitor, UpdateAnomalySubscription, UpdateCostCategoryDefinition

## cloudcontrol (new service) — 2

GetResource, ListResources

## cloudformation — 17

CreateStackInstances, CreateStackSet, DeleteStackInstances, DeleteStackSet, DeregisterType, DescribeStackSet, DescribeStackSetOperation, DescribeType, DescribeTypeRegistration, ListStackInstances, ListStackSets, ListTypeRegistrations, ListTypeVersions, ListTypes, RegisterType, SetTypeDefaultVersion, UpdateStackSet

## cloudfront — 1

TestFunction

## cloudtrail (new service) — 17

AddTags, CreateTrail, DeleteTrail, DescribeTrails, GetEventSelectors, GetInsightSelectors, GetTrail, GetTrailStatus, ListTags, ListTrails, LookupEvents, PutEventSelectors, PutInsightSelectors, RemoveTags, StartLogging, StopLogging, UpdateTrail

## cloudwatch — 1

PutCompositeAlarm

## codeartifact (new service) — 21

AssociateExternalConnection, CreateDomain, CreateRepository, DeleteDomain, DeleteRepository, DescribeDomain, DescribeRepository, DisassociateExternalConnection, GetAuthorizationToken, GetRepositoryEndpoint, ListDomains, ListPackageVersionAssets, ListPackageVersions, ListPackages, ListRepositories, ListRepositoriesInDomain, ListTagsForResource, PutPackageOriginConfiguration, TagResource, UntagResource, UpdateRepository

## codebuild (new service) — 16

BatchDeleteBuilds, BatchGetBuilds, BatchGetProjects, CreateFleet, CreateProject, DeleteFleet, DeleteProject, DeleteSourceCredentials, ImportSourceCredentials, ListBuilds, ListBuildsForProject, ListFleets, ListProjects, ListSourceCredentials, StartBuild, UpdateProject

## codecommit (new service) — 15

CreateBranch, CreateCommit, CreatePullRequest, CreateRepository, DeleteBranch, DeleteRepository, GetBranch, GetFile, GetFolder, GetRepository, ListPullRequests, ListRepositories, ListTagsForResource, TagResource, UntagResource

## codeconnections (new service) — 7

CreateConnection, DeleteConnection, GetConnection, ListConnections, ListTagsForResource, TagResource, UntagResource

## codedeploy (new service) — 25

BatchGetApplications, BatchGetDeployments, ContinueDeployment, CreateApplication, CreateDeployment, CreateDeploymentConfig, CreateDeploymentGroup, DeleteApplication, DeleteDeploymentConfig, DeleteDeploymentGroup, GetApplication, GetDeployment, GetDeploymentConfig, GetDeploymentGroup, ListApplications, ListDeploymentConfigs, ListDeploymentGroups, ListDeployments, ListTagsForResource, PutLifecycleEventHookExecutionStatus, StopDeployment, TagResource, UntagResource, UpdateApplication, UpdateDeploymentGroup

## codepipeline (new service) — 18

CreatePipeline, DeletePipeline, DisableStageTransition, EnableStageTransition, GetPipeline, GetPipelineExecution, GetPipelineState, ListActionExecutions, ListPipelineExecutions, ListPipelines, ListTagsForResource, PutJobFailureResult, PutJobSuccessResult, StartPipelineExecution, StopPipelineExecution, TagResource, UntagResource, UpdatePipeline

## cognito-idp — 4

DeleteUserAttributes, GetSigningCertificate, GetTokensFromRefreshToken, UpdateUserPoolDomain

## config (new service) — 38

BatchGetAggregateResourceConfig, BatchGetResourceConfig, DeleteAggregationAuthorization, DeleteConfigRule, DeleteConfigurationAggregator, DeleteConfigurationRecorder, DeleteDeliveryChannel, DeleteOrganizationConformancePack, DeleteResourceConfig, DeleteRetentionConfiguration, DescribeAggregationAuthorizations, DescribeConfigRules, DescribeConfigurationAggregators, DescribeConfigurationRecorderStatus, DescribeConfigurationRecorders, DescribeDeliveryChannels, DescribeOrganizationConformancePackStatuses, DescribeOrganizationConformancePacks, DescribeRetentionConfigurations, GetOrganizationConformancePackDetailedStatus, GetResourceConfigHistory, ListAggregateDiscoveredResources, ListDiscoveredResources, ListTagsForResource, PutAggregationAuthorization, PutConfigRule, PutConfigurationAggregator, PutConfigurationRecorder, PutDeliveryChannel, PutEvaluations, PutOrganizationConformancePack, PutResourceConfig, PutRetentionConfiguration, SelectResourceConfig, StartConfigurationRecorder, StopConfigurationRecorder, TagResource, UntagResource

## dms (new service) — 35

AddTagsToResource, CreateEndpoint, CreateReplicationConfig, CreateReplicationInstance, CreateReplicationSubnetGroup, CreateReplicationTask, DeleteConnection, DeleteEndpoint, DeleteReplicationConfig, DeleteReplicationInstance, DeleteReplicationSubnetGroup, DeleteReplicationTask, DescribeConnections, DescribeEndpointSettings, DescribeEndpointTypes, DescribeEndpoints, DescribeReplicationConfigs, DescribeReplicationInstances, DescribeReplicationSubnetGroups, DescribeReplicationTableStatistics, DescribeReplicationTasks, DescribeReplications, DescribeTableStatistics, ListTagsForResource, ModifyEndpoint, ModifyReplicationConfig, ModifyReplicationInstance, ModifyReplicationSubnetGroup, ModifyReplicationTask, RemoveTagsFromResource, StartReplication, StartReplicationTask, StopReplication, StopReplicationTask, TestConnection

## docdb (new service) — 43

AddTagsToResource, CreateDBCluster, CreateDBClusterParameterGroup, CreateDBClusterSnapshot, CreateDBInstance, CreateDBSubnetGroup, CreateEventSubscription, CreateGlobalCluster, DeleteDBCluster, DeleteDBClusterParameterGroup, DeleteDBClusterSnapshot, DeleteDBInstance, DeleteDBSubnetGroup, DeleteEventSubscription, DeleteGlobalCluster, DescribeCertificates, DescribeDBClusterParameterGroups, DescribeDBClusterParameters, DescribeDBClusterSnapshots, DescribeDBClusters, DescribeDBEngineVersions, DescribeDBInstances, DescribeDBSubnetGroups, DescribeEngineDefaultClusterParameters, DescribeEventCategories, DescribeEventSubscriptions, DescribeEvents, DescribeGlobalClusters, DescribeOrderableDBInstanceOptions, FailoverGlobalCluster, ListTagsForResource, ModifyDBCluster, ModifyDBClusterParameterGroup, ModifyDBInstance, ModifyDBSubnetGroup, ModifyGlobalCluster, RebootDBInstance, RemoveFromGlobalCluster, RemoveTagsFromResource, ResetDBClusterParameterGroup, RestoreDBClusterFromSnapshot, StartDBCluster, StopDBCluster

## dsql (new service) — 16

CreateCluster, CreateStream, DeleteCluster, DeleteClusterPolicy, DeleteStream, GetCluster, GetClusterPolicy, GetStream, GetVpcEndpointServiceName, ListClusters, ListStreams, ListTagsForResource, PutClusterPolicy, TagResource, UntagResource, UpdateCluster

## dynamodb — 13

CreateGlobalTable, DescribeContributorInsights, DescribeEndpoints, DescribeGlobalTable, DescribeKinesisStreamingDestination, DescribeLimits, DisableKinesisStreamingDestination, EnableKinesisStreamingDestination, ListContributorInsights, ListGlobalTables, UpdateContributorInsights, UpdateGlobalTable, UpdateKinesisStreamingDestination

## ec2 — 111

AcceptTransitGatewayPeeringAttachment, AllocateHosts, AssignIpv6Addresses, AssignPrivateIpAddresses, AssociateIamInstanceProfile, AssociateSubnetCidrBlock, AssociateTransitGatewayRouteTable, AssociateVpcCidrBlock, AttachVpnGateway, CancelSpotFleetRequests, CancelSpotInstanceRequests, CopySnapshot, CreateCarrierGateway, CreateCustomerGateway, CreateDefaultSubnet, CreateDefaultVpc, CreateFleet, CreateSnapshots, CreateSpotDatafeedSubscription, CreateSubnetCidrReservation, CreateTransitGatewayPeeringAttachment, CreateTransitGatewayRoute, CreateTransitGatewayRouteTable, CreateVpcEndpointServiceConfiguration, CreateVpnConnection, CreateVpnGateway, DeleteCarrierGateway, DeleteCustomerGateway, DeleteFleets, DeleteSpotDatafeedSubscription, DeleteSubnetCidrReservation, DeleteTransitGatewayPeeringAttachment, DeleteTransitGatewayRoute, DeleteTransitGatewayRouteTable, DeleteVpcEndpointServiceConfigurations, DeleteVpnConnection, DeleteVpnGateway, DescribeCarrierGateways, DescribeCustomerGateways, DescribeFleetInstances, DescribeFleets, DescribeHosts, DescribeIamInstanceProfileAssociations, DescribeReservedInstances, DescribeReservedInstancesOfferings, DescribeSnapshotAttribute, DescribeSpotFleetInstances, DescribeSpotFleetRequests, DescribeSpotInstanceRequests, DescribeSpotPriceHistory, DescribeTransitGatewayAttachments, DescribeTransitGatewayPeeringAttachments, DescribeTransitGatewayRouteTables, DescribeVpcClassicLink, DescribeVpcClassicLinkDnsSupport, DescribeVpcEndpointServiceConfigurations, DescribeVpcEndpointServicePermissions, DescribeVpcEndpointServices, DescribeVpnConnections, DescribeVpnGateways, DetachVpnGateway, DisableEbsEncryptionByDefault, DisableTransitGatewayRouteTablePropagation, DisableVpcClassicLink, DisableVpcClassicLinkDnsSupport, DisassociateIamInstanceProfile, DisassociateSubnetCidrBlock, DisassociateTransitGatewayRouteTable, DisassociateVpcCidrBlock, EnableEbsEncryptionByDefault, EnableTransitGatewayRouteTablePropagation, EnableVolumeIO, EnableVpcClassicLink, EnableVpcClassicLinkDnsSupport, GetConsoleOutput, GetEbsEncryptionByDefault, GetInstanceUefiData, GetLaunchTemplateData, GetManagedResourceVisibility, GetPasswordData, GetSecurityGroupsForVpc, GetSubnetCidrReservations, ImportImage, ImportVolume, ModifyEbsDefaultKmsKeyId, ModifyHosts, ModifyInstanceMetadataOptions, ModifySecurityGroupRules, ModifySnapshotAttribute, ModifySpotFleetRequest, ModifyVolumeAttribute, ModifyVpcEndpointServiceConfiguration, ModifyVpcEndpointServicePermissions, ModifyVpcTenancy, MonitorInstances, PurchaseReservedInstancesOffering, RejectTransitGatewayPeeringAttachment, ReleaseHosts, ReplaceIamInstanceProfileAssociation, ReplaceRouteTableAssociation, RequestSpotFleet, RequestSpotInstances, ResetImageAttribute, ResetNetworkInterfaceAttribute, ResetSnapshotAttribute, SearchTransitGatewayRoutes, UnassignIpv6Addresses, UnassignPrivateIpAddresses, UnmonitorInstances, UpdateSecurityGroupRuleDescriptionsEgress, UpdateSecurityGroupRuleDescriptionsIngress

## ecr — 13

BatchGetRepositoryScanningConfiguration, DeleteRegistryPolicy, DescribeImageScanFindings, DescribeRegistry, GetLifecyclePolicyPreview, GetRegistryPolicy, GetRegistryScanningConfiguration, PutRegistryPolicy, PutRegistryScanningConfiguration, PutReplicationConfiguration, StartImageScan, StartLifecyclePolicyPreview, UntagResource

## ecs — 26

CreateDaemon, CreateTaskSet, DeleteAttributes, DeleteDaemon, DeleteDaemonTaskDefinition, DeleteTaskSet, DeregisterContainerInstance, DescribeContainerInstances, DescribeDaemon, DescribeDaemonDeployments, DescribeDaemonRevisions, DescribeDaemonTaskDefinition, DescribeTaskSets, ListAttributes, ListContainerInstances, ListDaemonDeployments, ListDaemonTaskDefinitions, ListDaemons, PutAttributes, RegisterContainerInstance, RegisterDaemonTaskDefinition, StartTask, UpdateContainerInstancesState, UpdateDaemon, UpdateServicePrimaryTaskSet, UpdateTaskSet

## efs (new service) — 23

CreateAccessPoint, CreateFileSystem, CreateMountTarget, DeleteAccessPoint, DeleteFileSystem, DeleteFileSystemPolicy, DeleteMountTarget, DescribeAccessPoints, DescribeBackupPolicy, DescribeFileSystemPolicy, DescribeFileSystems, DescribeLifecycleConfiguration, DescribeMountTargetSecurityGroups, DescribeMountTargets, ListTagsForResource, ModifyMountTargetSecurityGroups, PutBackupPolicy, PutFileSystemPolicy, PutLifecycleConfiguration, TagResource, UntagResource, UpdateFileSystem, UpdateFileSystemProtection

## eks — 1

DescribeAddonConfiguration

## elasticache — 3

CreateCacheSecurityGroup, DeleteCacheSecurityGroup, DescribeCacheSecurityGroups

## elasticbeanstalk (new service) — 19

CreateApplication, CreateApplicationVersion, CreateConfigurationTemplate, CreateEnvironment, DeleteApplication, DeleteApplicationVersion, DeleteConfigurationTemplate, DeleteEnvironmentConfiguration, DescribeApplicationVersions, DescribeApplications, DescribeConfigurationSettings, DescribeEnvironments, ListTagsForResource, TerminateEnvironment, UpdateApplication, UpdateApplicationVersion, UpdateConfigurationTemplate, UpdateEnvironment, UpdateTagsForResource

## elb — 22

ApplySecurityGroupsToLoadBalancer (new), AttachLoadBalancerToSubnets (new), ConfigureHealthCheck (new), CreateAppCookieStickinessPolicy (new), CreateLBCookieStickinessPolicy (new), CreateLoadBalancerListeners (new), CreateLoadBalancerPolicy (new), DeleteLoadBalancerListeners (new), DeleteLoadBalancerPolicy (new), DeregisterInstancesFromLoadBalancer (new), DescribeInstanceHealth (new), DescribeLoadBalancerPolicies (new), DetachLoadBalancerFromSubnets (new), DisableAvailabilityZonesForLoadBalancer (new), EnableAvailabilityZonesForLoadBalancer (new), RegisterInstancesWithLoadBalancer (new), SetLoadBalancerListenerSSLCertificate (new), SetLoadBalancerPoliciesForBackendServer (new), SetLoadBalancerPoliciesOfListener (new), DescribeCapacityReservation, ModifyCapacityReservation, ModifyListenerAttributes

## emr (new service) — 47

AddInstanceFleet, AddInstanceGroups, AddJobFlowSteps, AddTags, CreateSecurityConfiguration, DeleteSecurityConfiguration, DescribeCluster, DescribeJobFlows, DescribeSecurityConfiguration, DescribeStep, GetAutoTerminationPolicy, GetBlockPublicAccessConfiguration, ListBootstrapActions, ListClusters, ListInstanceFleets, ListInstanceGroups, ListInstances, ListReleaseLabels, ListSteps, ListSupportedInstanceTypes, ModifyCluster, ModifyInstanceFleet, ModifyInstanceGroups, PutAutoScalingPolicy, PutAutoTerminationPolicy, PutBlockPublicAccessConfiguration, RemoveAutoScalingPolicy, RemoveAutoTerminationPolicy, RemoveTags, RunJobFlow, SetTerminationProtection, SetVisibleToAllUsers, TerminateJobFlows, CancelJobRun, CreateApplication, DeleteApplication, GetApplication, GetJobRun, ListApplications, ListJobRuns, ListTagsForResource, StartApplication, StartJobRun, StopApplication, TagResource, UntagResource, UpdateApplication

## es — 8

CreateElasticsearchDomain (new), DeleteElasticsearchDomain (new), DescribeElasticsearchDomain (new), DescribeElasticsearchDomainConfig (new), DescribeElasticsearchDomains (new), GetCompatibleElasticsearchVersions (new), ListElasticsearchVersions (new), UpdateElasticsearchDomainConfig (new)

## eventbridgev2 (new service) — 24

CreateEventBus, CreateEventSource, CreateSubscriber, DeleteEventBus, DeleteEventSource, DeleteResourcePolicy, DeleteSubscriber, DescribeEventBus, DescribeEventSource, DescribeSubscriber, GetResourcePolicy, ListEventBuses, ListEventSources, ListResourcePolicies, ListSubscribers, ListTagsForResource, PutEvents, PutRawEvents, PutResourcePolicy, TagResource, UntagResource, UpdateEventBus, UpdateEventSource, UpdateSubscriber

## events — 9

CancelReplay, CreateArchive, DeleteArchive, DescribeArchive, DescribeReplay, ListArchives, ListReplays, StartReplay, UpdateArchive

## firehose — 2

StartDeliveryStreamEncryption, StopDeliveryStreamEncryption

## fis (new service) — 8

CreateExperimentTemplate, DeleteExperimentTemplate, GetExperiment, GetExperimentTemplate, ListExperimentTemplates, ListExperiments, StartExperiment, StopExperiment

## glacier (new service) — 19

AddTagsToVault, CreateVault, DeleteArchive, DeleteVault, DeleteVaultAccessPolicy, DeleteVaultNotifications, DescribeJob, DescribeVault, GetJobOutput, GetVaultAccessPolicy, GetVaultNotifications, InitiateJob, ListJobs, ListTagsForVault, ListVaults, RemoveTagsFromVault, SetVaultAccessPolicy, SetVaultNotifications, UploadArchive

## glue — 112

BatchCreatePartition (L1), BatchDeletePartition (L1), BatchDeleteTable (L1), BatchGetPartition (L1), BatchUpdatePartition, CheckSchemaVersionValidity, CreateCatalog, CreateClassifier, CreateConnection (L1), CreateCrawler (L1), CreateDatabase (L1), CreateJob (L1), CreatePartition (L1), CreatePartitionIndex, CreateRegistry, CreateSchema, CreateSecurityConfiguration, CreateTable (L1), CreateTrigger, CreateUserDefinedFunction, CreateWorkflow, DeleteCatalog, DeleteClassifier, DeleteColumnStatisticsForPartition, DeleteColumnStatisticsForTable, DeleteConnection (L1), DeleteCrawler (L1), DeleteDatabase (L1), DeleteJob (L1), DeletePartition (L1), DeletePartitionIndex, DeleteRegistry, DeleteResourcePolicy, DeleteSchema, DeleteSchemaVersions, DeleteSecurityConfiguration, DeleteTable (L1), DeleteTrigger, DeleteUserDefinedFunction, DeleteWorkflow, GetCatalog, GetCatalogImportStatus, GetCatalogs, GetClassifier, GetClassifiers, GetColumnStatisticsForPartition, GetColumnStatisticsForTable, GetConnection (L1), GetConnections (L1), GetCrawler (L1), GetCrawlers (L1), GetDatabase (L1), GetDatabases (L1), GetJob (L1), GetJobRun, GetJobRuns, GetJobs (L1), GetPartition (L1), GetPartitionIndexes (L1), GetPartitions (L1), GetRegistry, GetResourcePolicy, GetSchema, GetSchemaByDefinition, GetSchemaVersion, GetSchemaVersionsDiff, GetSecurityConfiguration, GetSecurityConfigurations, GetTable (L1), GetTableVersion (L1), GetTableVersions (L1), GetTables (L1), GetTags (L1), GetTrigger, GetTriggers, GetUserDefinedFunction, GetUserDefinedFunctions, GetWorkflow, ImportCatalogToGlue, ListCrawlers (L1), ListCrawls, ListJobs (L1), ListRegistries, ListSchemaVersions, ListSchemas, ListWorkflows, PutResourcePolicy, PutSchemaVersionMetadata, QuerySchemaVersionMetadata, RegisterSchemaVersion, RemoveSchemaVersionMetadata, StartCrawler, StartJobRun, StartTrigger, StopCrawler (L1), StopTrigger, TagResource (L1), UntagResource (L1), UpdateClassifier, UpdateColumnStatisticsForPartition, UpdateColumnStatisticsForTable, UpdateConnection (L1), UpdateCrawler (L1), UpdateDatabase (L1), UpdateJob (L1), UpdatePartition (L1), UpdateRegistry, UpdateSchema, UpdateTable (L1), UpdateTrigger, UpdateUserDefinedFunction, UpdateWorkflow

## iam — 11

ChangePassword, CreateServiceSpecificCredential, DeleteServiceSpecificCredential, DisableOutboundWebIdentityFederation, EnableOutboundWebIdentityFederation, GenerateCredentialReport, GetAccountAuthorizationDetails, GetCredentialReport, GetOutboundWebIdentityFederationInfo, ResetServiceSpecificCredential, UpdateServiceSpecificCredential

## iot-data (new service) — 5

DeleteThingShadow, GetThingShadow, ListNamedShadowsForThing, Publish, UpdateThingShadow

## iot (new service) — 109

AddThingToBillingGroup, AddThingToThingGroup, AttachPolicy, AttachPrincipalPolicy, AttachThingPrincipal, CancelJob, CancelJobExecution, CreateBillingGroup, CreateCertificateFromCsr, CreateDomainConfiguration, CreateDynamicThingGroup, CreateJob, CreateJobTemplate, CreateKeysAndCertificate, CreatePolicy, CreatePolicyVersion, CreateRoleAlias, CreateThing, CreateThingGroup, CreateThingType, CreateTopicRule, CreateTopicRuleDestination, DeleteBillingGroup, DeleteCACertificate, DeleteCertificate, DeleteDomainConfiguration, DeleteDynamicThingGroup, DeleteJob, DeleteJobExecution, DeleteJobTemplate, DeletePolicy, DeletePolicyVersion, DeleteRoleAlias, DeleteThing, DeleteThingGroup, DeleteThingType, DeleteTopicRule, DeleteTopicRuleDestination, DeprecateThingType, DescribeBillingGroup, DescribeCACertificate, DescribeCertificate, DescribeDomainConfiguration, DescribeEndpoint, DescribeJob, DescribeJobExecution, DescribeJobTemplate, DescribeRoleAlias, DescribeThing, DescribeThingGroup, DescribeThingType, DetachPolicy, DetachPrincipalPolicy, DetachThingPrincipal, DisableTopicRule, EnableTopicRule, GetIndexingConfiguration, GetJobDocument, GetPolicy, GetPolicyVersion, GetRegistrationCode, GetTopicRule, ListAttachedPolicies, ListBillingGroups, ListCertificates, ListCertificatesByCA, ListDomainConfigurations, ListJobExecutionsForJob, ListJobExecutionsForThing, ListJobTemplates, ListJobs, ListPolicies, ListPolicyPrincipals, ListPolicyVersions, ListPrincipalPolicies, ListPrincipalThings, ListRoleAliases, ListTagsForResource, ListTargetsForPolicy, ListThingGroups, ListThingGroupsForThing, ListThingPrincipals, ListThingPrincipalsV2, ListThingTypes, ListThings, ListThingsInBillingGroup, ListThingsInThingGroup, ListTopicRules, RegisterCACertificate, RegisterCertificate, RegisterCertificateWithoutCA, RemoveThingFromBillingGroup, RemoveThingFromThingGroup, ReplaceTopicRule, SearchIndex, SetDefaultPolicyVersion, TagResource, UntagResource, UpdateBillingGroup, UpdateCACertificate, UpdateCertificate, UpdateDomainConfiguration, UpdateDynamicThingGroup, UpdateEventConfigurations, UpdateIndexingConfiguration, UpdateRoleAlias, UpdateThing, UpdateThingGroup, UpdateThingGroupsForThing

## iotwireless (new service) — 22

CreateDestination, CreateDeviceProfile, CreateServiceProfile, CreateWirelessDevice, CreateWirelessGateway, DeleteDestination, DeleteDeviceProfile, DeleteServiceProfile, DeleteWirelessDevice, DeleteWirelessGateway, GetDestination, GetDeviceProfile, GetServiceProfile, GetWirelessDevice, GetWirelessGateway, ListDestinations, ListDeviceProfiles, ListServiceProfiles, ListWirelessDevices, ListWirelessGateways, UpdateWirelessDevice, UpdateWirelessGateway

## kafka — 5

UpdateConnectivity, UpdateClusterConfiguration, UpdateMonitoring, UpdateSecurity, UpdateStorage

## kinesis — 11

CreateChannel, DeleteChannel, DescribeAccountSettings, DescribeChannel, ListChannels, SubscribeToShard, UpdateAccountSettings, UpdateChannel, UpdateMaxRecordSize, UpdateStreamRecordDistributionStrategy, UpdateStreamWarmThroughput

## kinesisanalyticsv2 (new service) — 15

AddApplicationCloudWatchLoggingOption, AddApplicationVpcConfiguration, CreateApplication, DeleteApplication, DeleteApplicationCloudWatchLoggingOption, DeleteApplicationVpcConfiguration, DescribeApplication, ListApplications, ListTagsForResource, StartApplication, StopApplication, TagResource, UntagResource, UpdateApplication, UpdateApplicationMaintenanceConfiguration

## kms — 2

DeriveSharedSecret, ReplicateKey

## lakeformation (new service) — 9

DeregisterResource, DescribeResource, GetDataLakeSettings, GrantPermissions, ListPermissions, ListResources, PutDataLakeSettings, RegisterResource, RevokePermissions

## lambda-microvms (new service) — 24

CreateMicrovmAuthToken, CreateMicrovmImage, CreateMicrovmShellAuthToken, DeleteMicrovmImage, DeleteMicrovmImageVersion, GetMicrovm, GetMicrovmImage, GetMicrovmImageBuild, GetMicrovmImageVersion, ListManagedMicrovmImageVersions, ListManagedMicrovmImages, ListMicrovmImageBuilds, ListMicrovmImageVersions, ListMicrovmImages, ListMicrovms, ListTags, ResumeMicrovm, RunMicrovm, SuspendMicrovm, TagResource, TerminateMicrovm, UntagResource, UpdateMicrovmImage, UpdateMicrovmImageVersion

## lambda-web — 17

CreateWebFunction (new), CreateWebFunctionEndpoint (new), CreateWebFunctionRevision (new), DeleteResourcePolicy, DeleteWebFunction (new), DeleteWebFunctionEndpoint (new), DeleteWebFunctionRevision (new), GetResourcePolicy, GetWebAccountSettings (new), GetWebFunction (new), GetWebFunctionEndpoint (new), GetWebFunctionRevision (new), ListWebFunctionEndpoints (new), ListWebFunctionRevisions (new), ListWebFunctions (new), PutResourcePolicy, UpdateWebFunctionEndpoint (new)

## lambda — 41

AddLayerVersionPermission, CheckpointDurableExecution, CreateCapacityProvider, CreateCodeSigningConfig, DeleteCapacityProvider, DeleteCodeSigningConfig, DeleteFunctionCodeSigningConfig, DeleteProvisionedConcurrencyConfig, DeleteResourcePolicy, GetCapacityProvider, GetCodeSigningConfig, GetDurableExecution, GetDurableExecutionHistory, GetDurableExecutionState, GetFunctionScalingConfig, GetLayerVersionPolicy, GetProvisionedConcurrencyConfig, GetResourcePolicy, ListCapacityProviders, ListCodeSigningConfigs, ListDurableExecutionsByFunction, ListFunctionVersionsByCapacityProvider, ListFunctionsByCodeSigningConfig, ListProvisionedConcurrencyConfigs, PutFunctionCodeSigningConfig, PutFunctionScalingConfig, PutProvisionedConcurrencyConfig, PutResourcePolicy, RemoveLayerVersionPermission, SendDurableExecutionCallbackFailure, SendDurableExecutionCallbackHeartbeat, SendDurableExecutionCallbackSuccess, StopDurableExecution, UpdateCapacityProvider, UpdateCodeSigningConfig, CreateNetworkConnector (new), DeleteNetworkConnector (new), GetNetworkConnector (new), ListNetworkConnectorVersions (new), ListNetworkConnectors (new), UpdateNetworkConnector (new)

## logs — 15

AssociateKmsKey, DeleteDataProtectionPolicy, DeleteDestination, DescribeDestinations, DescribeQueries, DisassociateKmsKey, GetDataProtectionPolicy, GetQueryResults, ListLogGroups, PutDataProtectionPolicy, PutDestination, PutDestinationPolicy, StartQuery, StopQuery, UntagLogGroup

## managedblockchain (new service) — 20

CreateMember, CreateNetwork, CreateNode, CreateProposal, DeleteMember, DeleteNode, GetMember, GetNetwork, GetNode, GetProposal, ListInvitations, ListMembers, ListNetworks, ListNodes, ListProposalVotes, ListProposals, RejectInvitation, UpdateMember, UpdateNode, VoteOnProposal

## mediaconvert (new service) — 6

CreateJob, CreateQueue, DeleteQueue, GetJob, ListJobs, ListQueues

## mq (new service) — 12

CreateBroker, CreateConfiguration, CreateTags, DeleteBroker, DeleteConfiguration, DeleteTags, DescribeBroker, DescribeBrokerEngineTypes, DescribeConfiguration, ListBrokers, ListConfigurations, ListTags

## mwaa (new service) — 8

CreateEnvironment, DeleteEnvironment, GetEnvironment, ListEnvironments, ListTagsForResource, TagResource, UntagResource, UpdateEnvironment

## neptune (new service) — 56

AddRoleToDBCluster, AddTagsToResource, CopyDBParameterGroup, CreateDBCluster, CreateDBClusterEndpoint, CreateDBClusterParameterGroup, CreateDBClusterSnapshot, CreateDBInstance, CreateDBParameterGroup, CreateDBSubnetGroup, CreateEventSubscription, CreateGlobalCluster, DeleteDBCluster, DeleteDBClusterEndpoint, DeleteDBClusterParameterGroup, DeleteDBClusterSnapshot, DeleteDBInstance, DeleteDBParameterGroup, DeleteDBSubnetGroup, DeleteEventSubscription, DeleteGlobalCluster, DescribeDBClusterEndpoints, DescribeDBClusterParameterGroups, DescribeDBClusterParameters, DescribeDBClusterSnapshots, DescribeDBClusters, DescribeDBEngineVersions, DescribeDBInstances, DescribeDBParameterGroups, DescribeDBParameters, DescribeDBSubnetGroups, DescribeEngineDefaultClusterParameters, DescribeEngineDefaultParameters, DescribeEventCategories, DescribeEventSubscriptions, DescribeEvents, DescribeGlobalClusters, DescribeOrderableDBInstanceOptions, FailoverGlobalCluster, ListTagsForResource, ModifyDBCluster, ModifyDBClusterEndpoint, ModifyDBClusterParameterGroup, ModifyDBInstance, ModifyDBParameterGroup, ModifyDBSubnetGroup, ModifyGlobalCluster, RebootDBInstance, RemoveFromGlobalCluster, RemoveRoleFromDBCluster, RemoveTagsFromResource, ResetDBClusterParameterGroup, ResetDBParameterGroup, RestoreDBClusterFromSnapshot, StartDBCluster, StopDBCluster

## opensearch — 2

DescribeDomainChangeProgress, UpgradeDomain

## organizations — 4

DeregisterDelegatedAdministrator, ListDelegatedAdministrators, ListDelegatedServicesForAccount, RegisterDelegatedAdministrator

## ram (new service) — 20

AcceptResourceShareInvitation, AssociateResourceShare, CreatePermission, CreateResourceShare, DeletePermission, DeleteResourceShare, DisassociateResourceShare, EnableSharingWithAwsOrganization, GetPermission, GetResourceShareAssociations, GetResourceShareInvitations, GetResourceShares, ListPermissions, ListResourceSharePermissions, ListResourceTypes, ListResources, RejectResourceShareInvitation, TagResource, UntagResource, UpdateResourceShare

## rds — 53

AddRoleToDBCluster, AddRoleToDBInstance, CopyOptionGroup, CreateDBClusterEndpoint, CreateDBProxy, CreateDBProxyEndpoint, CreateDBShardGroup, CreateEventSubscription, CreateGlobalCluster, CreateOptionGroup, DeleteDBClusterEndpoint, DeleteDBProxy, DeleteDBProxyEndpoint, DeleteDBShardGroup, DeleteEventSubscription, DeleteGlobalCluster, DeleteOptionGroup, DeregisterDBProxyTargets, DescribeCertificates, DescribeDBClusterEndpoints, DescribeDBProxies, DescribeDBProxyEndpoints, DescribeDBProxyTargetGroups, DescribeDBProxyTargets, DescribeDBShardGroups, DescribeEngineDefaultClusterParameters, DescribeEngineDefaultParameters, DescribeEventCategories, DescribeEventSubscriptions, DescribeGlobalClusters, DescribeOptionGroupOptions, DescribeOptionGroups, DisableHttpEndpoint, EnableHttpEndpoint, FailoverGlobalCluster, ModifyCertificates, ModifyCurrentDBClusterCapacity, ModifyDBClusterEndpoint, ModifyDBProxyTargetGroup, ModifyDBShardGroup, ModifyGlobalCluster, ModifyOptionGroup, RebootDBShardGroup, RegisterDBProxyTargets, RemoveFromGlobalCluster, RemoveRoleFromDBCluster, RemoveRoleFromDBInstance, BatchExecuteStatement (new), BeginTransaction (new), CommitTransaction (new), ExecuteSql (new), ExecuteStatement (new), RollbackTransaction (new)

## redshift — 45

AuthorizeClusterSecurityGroupIngress, CreateCluster (L1), CreateClusterParameterGroup (L1), CreateClusterSecurityGroup, CreateClusterSnapshot (L1), CreateClusterSubnetGroup (L1), CreateSnapshotCopyGrant, CreateTags (L1), DeleteCluster (L1), DeleteClusterParameterGroup (L1), DeleteClusterSecurityGroup, DeleteClusterSnapshot (L1), DeleteClusterSubnetGroup (L1), DeleteSnapshotCopyGrant, DeleteTags (L1), DescribeClusterParameterGroups (L1), DescribeClusterParameters (L1), DescribeClusterSecurityGroups, DescribeClusterSnapshots (L1), DescribeClusterSubnetGroups (L1), DescribeClusters (L1), DescribeDefaultClusterParameters, DescribeLoggingStatus (L1), DescribeSnapshotCopyGrants, DescribeTags (L1), DisableLogging, DisableSnapshotCopy, EnableLogging, EnableSnapshotCopy, GetClusterCredentials, ModifyCluster (L1), ModifyClusterIamRoles (L1), ModifyClusterParameterGroup (L1), ModifyClusterSubnetGroup (L1), ModifySnapshotCopyRetentionPeriod, PauseCluster (L1), RebootCluster (L1), RestoreFromClusterSnapshot (L1), ResumeCluster (L1), DescribeStatement (new), DescribeTable (new), ExecuteStatement (new), GetStatementResult (new), ListDatabases (new), ListTables (new)

## resource-groups (new service) — 16

CancelTagSyncTask, CreateGroup, DeleteGroup, GetGroup, GetGroupConfiguration, GetGroupQuery, GetTagSyncTask, GetTags, ListGroups, ListTagSyncTasks, PutGroupConfiguration, StartTagSyncTask, Tag, Untag, UpdateGroup, UpdateGroupQuery

## route53 — 9

ActivateKeySigningKey, CreateKeySigningKey, DeactivateKeySigningKey, DeleteKeySigningKey, DisableHostedZoneDNSSEC, EnableHostedZoneDNSSEC, GetDNSSEC, GetHealthCheckStatus, ListTagsForResources

## route53resolver (new service) — 51

AssociateFirewallRuleGroup, AssociateResolverEndpointIpAddress, AssociateResolverQueryLogConfig, AssociateResolverRule, CreateFirewallDomainList, CreateFirewallRule, CreateFirewallRuleGroup, CreateResolverEndpoint, CreateResolverQueryLogConfig, CreateResolverRule, DeleteFirewallDomainList, DeleteFirewallRule, DeleteFirewallRuleGroup, DeleteResolverEndpoint, DeleteResolverQueryLogConfig, DeleteResolverRule, DisassociateFirewallRuleGroup, DisassociateResolverEndpointIpAddress, DisassociateResolverQueryLogConfig, DisassociateResolverRule, GetFirewallConfig, GetFirewallDomainList, GetFirewallRuleGroup, GetFirewallRuleGroupAssociation, GetResolverDnssecConfig, GetResolverEndpoint, GetResolverQueryLogConfig, GetResolverQueryLogConfigAssociation, GetResolverRule, GetResolverRuleAssociation, ListFirewallConfigs, ListFirewallDomainLists, ListFirewallDomains, ListFirewallRuleGroups, ListFirewallRules, ListResolverDnssecConfigs, ListResolverEndpointIpAddresses, ListResolverEndpoints, ListResolverQueryLogConfigAssociations, ListResolverQueryLogConfigs, ListResolverRuleAssociations, ListResolverRules, ListTagsForResource, TagResource, UntagResource, UpdateFirewallConfig, UpdateFirewallDomains, UpdateFirewallRule, UpdateFirewallRuleGroupAssociation, UpdateResolverDnssecConfig, UpdateResolverEndpoint

## s3 — 42

GetBucketLifecycle (new), GetBucketNotification (new), GetBucketPolicyStatus, GetObjectAcl, GetObjectAttributes, GetObjectLegalHold, GetObjectRetention, GetObjectTorrent, ListDirectoryBuckets, PutBucketLifecycle (new), PutBucketNotification (new), PutObjectAcl, PutObjectLegalHold, PutObjectRetention, RenameObject, RestoreObject, SelectObjectContent, CreateAccessPoint, CreateMultiRegionAccessPoint, DeleteAccessPoint, DeleteAccessPointPolicy, DeleteMultiRegionAccessPoint, DeleteStorageLensConfiguration, DescribeMultiRegionAccessPointOperation, GetAccessPoint, GetAccessPointPolicy, GetAccessPointPolicyStatus, GetAccessPointScope, GetMultiRegionAccessPoint, GetMultiRegionAccessPointPolicy, GetMultiRegionAccessPointPolicyStatus, GetStorageLensConfiguration, GetStorageLensConfigurationTagging, ListAccessPoints, ListAccessPointsForDirectoryBuckets, ListMultiRegionAccessPoints, ListStorageLensConfigurations, PutAccessPointPolicy, PutAccessPointScope, PutMultiRegionAccessPointPolicy, PutStorageLensConfiguration, PutStorageLensConfigurationTagging

## s3files (new service) — 21

CreateAccessPoint, CreateFileSystem, CreateMountTarget, DeleteAccessPoint, DeleteFileSystem, DeleteFileSystemPolicy, DeleteMountTarget, GetAccessPoint, GetFileSystem, GetFileSystemPolicy, GetMountTarget, GetSynchronizationConfiguration, ListAccessPoints, ListFileSystems, ListMountTargets, ListTagsForResource, PutFileSystemPolicy, PutSynchronizationConfiguration, TagResource, UntagResource, UpdateMountTarget

## s3tables (new service) — 26

CreateNamespace, CreateTable, CreateTableBucket, DeleteNamespace, DeleteTable, DeleteTableBucket, DeleteTableBucketEncryption, GetNamespace, GetTable, GetTableBucket, GetTableBucketEncryption, GetTableBucketMaintenanceConfiguration, GetTableEncryption, GetTableMaintenanceConfiguration, GetTableMetadataLocation, ListNamespaces, ListTableBuckets, ListTables, ListTagsForResource, PutTableBucketEncryption, PutTableBucketMaintenanceConfiguration, PutTableMaintenanceConfiguration, RenameTable, TagResource, UntagResource, UpdateTableMetadataLocation

## sagemaker (new service) — 121

AddTags, AssociateTrialComponent, CreateAutoMLJobV2, CreateCluster, CreateCompilationJob, CreateDataQualityJobDefinition, CreateDomain, CreateEndpoint, CreateEndpointConfig, CreateExperiment, CreateFeatureGroup, CreateHyperParameterTuningJob, CreateModel, CreateModelBiasJobDefinition, CreateModelCard, CreateModelExplainabilityJobDefinition, CreateModelPackage, CreateModelPackageGroup, CreateModelQualityJobDefinition, CreateNotebookInstance, CreateNotebookInstanceLifecycleConfig, CreatePipeline, CreateProcessingJob, CreateTrainingJob, CreateTransformJob, CreateTrial, CreateTrialComponent, CreateUserProfile, DeleteCluster, DeleteCompilationJob, DeleteDataQualityJobDefinition, DeleteDomain, DeleteEndpoint, DeleteEndpointConfig, DeleteExperiment, DeleteHyperParameterTuningJob, DeleteModel, DeleteModelBiasJobDefinition, DeleteModelCard, DeleteModelExplainabilityJobDefinition, DeleteModelQualityJobDefinition, DeleteNotebookInstance, DeleteNotebookInstanceLifecycleConfig, DeletePipeline, DeleteTags, DeleteTrial, DeleteTrialComponent, DeleteUserProfile, DescribeAutoMLJobV2, DescribeCluster, DescribeClusterNode, DescribeCompilationJob, DescribeDataQualityJobDefinition, DescribeDomain, DescribeEndpoint, DescribeEndpointConfig, DescribeExperiment, DescribeFeatureGroup, DescribeHyperParameterTuningJob, DescribeModel, DescribeModelBiasJobDefinition, DescribeModelCard, DescribeModelExplainabilityJobDefinition, DescribeModelPackage, DescribeModelPackageGroup, DescribeModelQualityJobDefinition, DescribeNotebookInstance, DescribeNotebookInstanceLifecycleConfig, DescribePipeline, DescribePipelineDefinitionForExecution, DescribePipelineExecution, DescribeProcessingJob, DescribeTrainingJob, DescribeTransformJob, DescribeTrial, DescribeTrialComponent, DescribeUserProfile, DisassociateTrialComponent, ListAutoMLJobs, ListClusterNodes, ListClusters, ListCompilationJobs, ListDataQualityJobDefinitions, ListDomains, ListEndpointConfigs, ListEndpoints, ListExperiments, ListHyperParameterTuningJobs, ListModelBiasJobDefinitions, ListModelCardVersions, ListModelCards, ListModelExplainabilityJobDefinitions, ListModelPackageGroups, ListModelPackages, ListModelQualityJobDefinitions, ListModels, ListNotebookInstances, ListPipelineExecutions, ListPipelineParametersForExecution, ListPipelines, ListProcessingJobs, ListTags, ListTrainingJobs, ListTransformJobs, ListTrialComponents, ListTrials, ListUserProfiles, Search, StartNotebookInstance, StartPipelineExecution, StopAutoMLJob, StopNotebookInstance, UpdateDomain, UpdateEndpoint, UpdateEndpointWeightsAndCapacities, UpdateModelCard, UpdateModelPackage, UpdatePipeline, UpdateTrialComponent, UpdateUserProfile, InvokeEndpoint

## secretsmanager — 5

CancelRotateSecret, RemoveRegionsFromReplication, ReplicateSecretToRegions, RotateSecret, ValidateResourcePolicy

## serverlessrepo (new service) — 9

CreateApplication, CreateApplicationVersion, CreateCloudFormationChangeSet, CreateCloudFormationTemplate, DeleteApplication, GetApplication, GetCloudFormationTemplate, ListApplicationVersions, ListApplications

## servicediscovery (new service) — 23

CreateHttpNamespace, CreatePrivateDnsNamespace, CreatePublicDnsNamespace, CreateService, DeleteNamespace, DeleteService, DeregisterInstance, DiscoverInstances, GetInstance, GetNamespace, GetOperation, GetService, ListInstances, ListNamespaces, ListServices, ListTagsForResource, RegisterInstance, TagResource, UntagResource, UpdateHttpNamespace, UpdatePrivateDnsNamespace, UpdatePublicDnsNamespace, UpdateService

## ses — 1

UpdateConfigurationSetReputationMetricsEnabled

## shield (new service) — 12

CreateProtection, CreateSubscription, DeleteProtection, DescribeProtection, DescribeSubscription, DisableApplicationLayerAutomaticResponse, EnableApplicationLayerAutomaticResponse, ListProtections, ListTagsForResource, TagResource, UntagResource, UpdateApplicationLayerAutomaticResponse

## sns — 13

CreatePlatformApplication, CreatePlatformEndpoint, DeleteEndpoint, DeletePlatformApplication, GetDataProtectionPolicy, GetEndpointAttributes, GetPlatformApplicationAttributes, ListEndpointsByPlatformApplication, ListPhoneNumbersOptedOut, ListPlatformApplications, PutDataProtectionPolicy, SetEndpointAttributes, SetPlatformApplicationAttributes

## ssm — 36

CancelCommand, CreateDocument, CreateMaintenanceWindow, CreatePatchBaseline, DeleteDocument, DeleteMaintenanceWindow, DeletePatchBaseline, DeregisterPatchBaselineForPatchGroup, DeregisterTargetFromMaintenanceWindow, DeregisterTaskFromMaintenanceWindow, DescribeDocument, DescribeDocumentPermission, DescribeInstanceInformation, DescribeMaintenanceWindowTargets, DescribeMaintenanceWindowTasks, DescribeMaintenanceWindows, DescribePatchBaselines, GetCommandInvocation, GetDocument, GetMaintenanceWindow, GetPatchBaseline, GetPatchBaselineForPatchGroup, ListCommandInvocations, ListCommands, ListDocuments, ModifyDocumentPermission, RegisterPatchBaselineForPatchGroup, RegisterTargetWithMaintenanceWindow, RegisterTaskWithMaintenanceWindow, SendCommand, UpdateDocument, UpdateDocumentDefaultVersion, UpdateMaintenanceWindow, UpdateMaintenanceWindowTarget, UpdateMaintenanceWindowTask, UpdatePatchBaseline

## sts — 3

AssumeRoleWithSAML, GetFederationToken, GetWebIdentityToken

## support (new service) — 5

CreateCase, DescribeCases, DescribeTrustedAdvisorChecks, RefreshTrustedAdvisorCheck, ResolveCase

## swf (new service) — 30

CountPendingActivityTasks, CountPendingDecisionTasks, DeprecateActivityType, DeprecateDomain, DeprecateWorkflowType, DescribeActivityType, DescribeDomain, DescribeWorkflowExecution, DescribeWorkflowType, GetWorkflowExecutionHistory, ListActivityTypes, ListClosedWorkflowExecutions, ListDomains, ListOpenWorkflowExecutions, ListWorkflowTypes, PollForActivityTask, PollForDecisionTask, RecordActivityTaskHeartbeat, RegisterActivityType, RegisterDomain, RegisterWorkflowType, RespondActivityTaskCompleted, RespondActivityTaskFailed, RespondDecisionTaskCompleted, SignalWorkflowExecution, StartWorkflowExecution, TerminateWorkflowExecution, UndeprecateActivityType, UndeprecateDomain, UndeprecateWorkflowType

## textract (new service) — 5

DetectDocumentText, GetDocumentAnalysis, GetDocumentTextDetection, StartDocumentAnalysis, StartDocumentTextDetection

## timestream-query (new service) — 22

CreateScheduledQuery, DeleteScheduledQuery, DescribeEndpoints, DescribeScheduledQuery, ExecuteScheduledQuery, ListScheduledQueries, ListTagsForResource, Query, TagResource, UntagResource, UpdateScheduledQuery, CreateDatabase, CreateTable, DeleteDatabase, DeleteTable, DescribeDatabase, DescribeTable, ListDatabases, ListTables, UpdateDatabase, UpdateTable, WriteRecords

## transcribe (new service) — 16

CreateMedicalVocabulary, CreateVocabulary, DeleteMedicalTranscriptionJob, DeleteMedicalVocabulary, DeleteTranscriptionJob, DeleteVocabulary, GetMedicalTranscriptionJob, GetMedicalVocabulary, GetTranscriptionJob, GetVocabulary, ListMedicalTranscriptionJobs, ListMedicalVocabularies, ListTranscriptionJobs, ListVocabularies, StartMedicalTranscriptionJob, StartTranscriptionJob

## transfer (new service) — 14

CreateServer, CreateUser, DeleteServer, DeleteSshPublicKey, DeleteUser, DescribeServer, DescribeUser, ImportSshPublicKey, ListServers, ListUsers, StartServer, StopServer, UpdateServer, UpdateUser

## verifiedpermissions (new service) — 34

BatchGetPolicy, BatchIsAuthorized, BatchIsAuthorizedWithToken, CreateIdentitySource, CreatePolicy, CreatePolicyStore, CreatePolicyStoreAlias, CreatePolicyTemplate, DeleteIdentitySource, DeletePolicy, DeletePolicyStore, DeletePolicyStoreAlias, DeletePolicyTemplate, GetIdentitySource, GetPolicy, GetPolicyStore, GetPolicyStoreAlias, GetPolicyTemplate, GetSchema, IsAuthorized, IsAuthorizedWithToken, ListIdentitySources, ListPolicies, ListPolicyStoreAliases, ListPolicyStores, ListPolicyTemplates, ListTagsForResource, PutSchema, TagResource, UntagResource, UpdateIdentitySource, UpdatePolicy, UpdatePolicyStore, UpdatePolicyTemplate
