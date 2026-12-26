//! AWS managed policies MCLE knows: name, path and an approximation of the real document.

use serde_json::{json, Value};

pub struct Managed {
    pub name: &'static str,
    pub path: &'static str,
    /// Allowed actions on every resource, space-separated.
    actions: &'static str,
}

const fn m(path: &'static str, name: &'static str, actions: &'static str) -> Managed {
    Managed {
        name,
        path,
        actions,
    }
}

const LOGS: &str = "logs:CreateLogGroup logs:CreateLogStream logs:PutLogEvents";
const SERVICE_ROLE: &str = "/service-role/";
const JOB: &str = "/job-function/";

/// Sorted by name.
pub const ALL: &[Managed] = &[
    m("/", "AWSCertificateManagerFullAccess", "acm:*"),
    m("/", "AWSCertificateManagerReadOnly", "acm:DescribeCertificate acm:ListCertificates acm:GetCertificate acm:ListTagsForCertificate acm:GetAccountConfiguration"),
    m("/", "AWSCloudFormationFullAccess", "cloudformation:*"),
    m("/", "AWSCloudFormationReadOnlyAccess", "cloudformation:Describe* cloudformation:EstimateTemplateCost cloudformation:Get* cloudformation:List* cloudformation:ValidateTemplate"),
    m("/", "AWSCodeBuildAdminAccess", "codebuild:* logs:GetLogEvents logs:DeleteLogGroup s3:GetBucketLocation s3:ListAllMyBuckets"),
    m("/", "AWSCodeBuildDeveloperAccess", "codebuild:StartBuild codebuild:StopBuild codebuild:RetryBuild codebuild:BatchGet* codebuild:Get* codebuild:List* logs:GetLogEvents s3:ListAllMyBuckets"),
    m("/", "AWSGlueConsoleFullAccess", "glue:* iam:ListRoles iam:PassRole s3:ListAllMyBuckets s3:ListBucket s3:GetBucketLocation"),
    m(SERVICE_ROLE, "AWSGlueServiceRole", "glue:* s3:GetBucketLocation s3:ListBucket s3:ListAllMyBuckets s3:GetBucketAcl s3:GetObject s3:PutObject s3:DeleteObject ec2:Describe* ec2:CreateNetworkInterface ec2:DeleteNetworkInterface iam:ListRolePolicies iam:GetRole iam:GetRolePolicy cloudwatch:PutMetricData logs:CreateLogGroup logs:CreateLogStream logs:PutLogEvents"),
    m("/", "AWSKeyManagementServicePowerUser", "kms:CreateAlias kms:CreateKey kms:DeleteAlias kms:Describe* kms:GenerateRandom kms:Get* kms:List* kms:TagResource kms:UntagResource iam:ListGroups iam:ListRoles iam:ListUsers"),
    m(SERVICE_ROLE, "AWSLambdaBasicExecutionRole", LOGS),
    m(SERVICE_ROLE, "AWSLambdaDynamoDBExecutionRole", "dynamodb:DescribeStream dynamodb:GetRecords dynamodb:GetShardIterator dynamodb:ListStreams logs:CreateLogGroup logs:CreateLogStream logs:PutLogEvents"),
    m("/", "AWSLambdaExecute", "logs:* s3:GetObject s3:PutObject"),
    m(SERVICE_ROLE, "AWSLambdaKinesisExecutionRole", "kinesis:DescribeStream kinesis:DescribeStreamSummary kinesis:GetRecords kinesis:GetShardIterator kinesis:ListShards kinesis:ListStreams kinesis:SubscribeToShard logs:CreateLogGroup logs:CreateLogStream logs:PutLogEvents"),
    m(SERVICE_ROLE, "AWSLambdaMSKExecutionRole", "kafka:DescribeCluster kafka:DescribeClusterV2 kafka:GetBootstrapBrokers ec2:CreateNetworkInterface ec2:DescribeNetworkInterfaces ec2:DescribeVpcs ec2:DeleteNetworkInterface ec2:DescribeSubnets ec2:DescribeSecurityGroups logs:CreateLogGroup logs:CreateLogStream logs:PutLogEvents"),
    m(SERVICE_ROLE, "AWSLambdaRole", "lambda:InvokeFunction"),
    m(SERVICE_ROLE, "AWSLambdaSQSQueueExecutionRole", "sqs:ReceiveMessage sqs:DeleteMessage sqs:GetQueueAttributes logs:CreateLogGroup logs:CreateLogStream logs:PutLogEvents"),
    m(SERVICE_ROLE, "AWSLambdaVPCAccessExecutionRole", "logs:CreateLogGroup logs:CreateLogStream logs:PutLogEvents ec2:CreateNetworkInterface ec2:DescribeNetworkInterfaces ec2:DescribeSubnets ec2:DeleteNetworkInterface ec2:AssignPrivateIpAddresses ec2:UnassignPrivateIpAddresses"),
    m("/", "AWSLambda_FullAccess", "lambda:* cloudformation:DescribeStacks cloudformation:ListStackResources cloudwatch:ListMetrics cloudwatch:GetMetricData ec2:DescribeSecurityGroups ec2:DescribeSubnets ec2:DescribeVpcs kms:ListAliases iam:GetPolicy iam:GetPolicyVersion iam:GetRole iam:GetRolePolicy iam:ListAttachedRolePolicies iam:ListRolePolicies iam:ListRoles iam:PassRole logs:DescribeLogGroups logs:DescribeLogStreams logs:FilterLogEvents states:DescribeStateMachine states:ListStateMachines tag:GetResources xray:GetTraceSummaries xray:BatchGetTraces"),
    m("/", "AWSLambda_ReadOnlyAccess", "lambda:Get* lambda:List* cloudformation:DescribeStacks cloudformation:ListStackResources cloudwatch:GetMetricData cloudwatch:ListMetrics ec2:DescribeSecurityGroups ec2:DescribeSubnets ec2:DescribeVpcs kms:ListAliases iam:GetPolicy iam:GetPolicyVersion iam:GetRole iam:GetRolePolicy iam:ListAttachedRolePolicies iam:ListRolePolicies iam:ListRoles logs:DescribeLogGroups logs:DescribeLogStreams logs:FilterLogEvents tag:GetResources"),
    m("/", "AWSStepFunctionsConsoleFullAccess", "states:* iam:ListRoles iam:PassRole lambda:ListFunctions"),
    m("/", "AWSStepFunctionsFullAccess", "states:*"),
    m("/", "AWSStepFunctionsReadOnlyAccess", "states:List* states:Describe* states:Get*"),
    m("/", "AWSXRayDaemonWriteAccess", "xray:PutTraceSegments xray:PutTelemetryRecords xray:GetSamplingRules xray:GetSamplingTargets xray:GetSamplingStatisticSummaries"),
    m("/", "AdministratorAccess", "*"),
    m("/", "AmazonAPIGatewayAdministrator", "apigateway:*"),
    m("/", "AmazonAPIGatewayInvokeFullAccess", "execute-api:Invoke execute-api:ManageConnections"),
    m(SERVICE_ROLE, "AmazonAPIGatewayPushToCloudWatchLogs", "logs:CreateLogGroup logs:CreateLogStream logs:DescribeLogGroups logs:DescribeLogStreams logs:PutLogEvents logs:GetLogEvents logs:FilterLogEvents"),
    m("/", "AmazonAthenaFullAccess", "athena:* glue:* s3:GetBucketLocation s3:GetObject s3:ListBucket s3:ListAllMyBuckets s3:PutObject sns:ListTopics cloudwatch:PutMetricAlarm cloudwatch:DescribeAlarms"),
    m("/", "AmazonBedrockFullAccess", "bedrock:* kms:DescribeKey iam:ListRoles ec2:DescribeVpcs ec2:DescribeSubnets ec2:DescribeSecurityGroups"),
    m("/", "AmazonBedrockReadOnly", "bedrock:Get* bedrock:List*"),
    m("/", "AmazonCognitoPowerUser", "cognito-identity:* cognito-idp:* cognito-sync:* iam:ListRoles iam:ListOpenIDConnectProviders sns:ListPlatformApplications"),
    m("/", "AmazonCognitoReadOnly", "cognito-identity:Describe* cognito-identity:Get* cognito-identity:List* cognito-idp:Describe* cognito-idp:AdminGet* cognito-idp:AdminList* cognito-idp:List* cognito-idp:Get* cognito-sync:Describe* cognito-sync:Get* cognito-sync:List* iam:ListOpenIDConnectProviders iam:ListRoles sns:ListPlatformApplications"),
    m("/", "AmazonDynamoDBFullAccess", "dynamodb:* dax:* application-autoscaling:* cloudwatch:DescribeAlarms cloudwatch:GetMetricData cloudwatch:PutMetricAlarm iam:GetRole iam:ListRoles kms:DescribeKey kms:ListAliases kinesis:ListStreams kinesis:DescribeStream"),
    m("/", "AmazonDynamoDBReadOnlyAccess", "dynamodb:BatchGetItem dynamodb:Describe* dynamodb:Get* dynamodb:List* dynamodb:PartiQLSelect dynamodb:Query dynamodb:Scan dax:Describe* dax:List* dax:GetItem dax:BatchGetItem dax:Query dax:Scan application-autoscaling:Describe* cloudwatch:Describe* cloudwatch:Get* cloudwatch:List* iam:GetRole iam:ListRoles kms:DescribeKey kms:ListAliases"),
    m("/", "AmazonEC2ContainerRegistryFullAccess", "ecr:* cloudtrail:LookupEvents"),
    m("/", "AmazonEC2ContainerRegistryPowerUser", "ecr:GetAuthorizationToken ecr:BatchCheckLayerAvailability ecr:GetDownloadUrlForLayer ecr:GetRepositoryPolicy ecr:DescribeRepositories ecr:ListImages ecr:DescribeImages ecr:BatchGetImage ecr:GetLifecyclePolicy ecr:GetLifecyclePolicyPreview ecr:ListTagsForResource ecr:DescribeImageScanFindings ecr:InitiateLayerUpload ecr:UploadLayerPart ecr:CompleteLayerUpload ecr:PutImage"),
    m("/", "AmazonEC2ContainerRegistryPullOnly", "ecr:GetAuthorizationToken ecr:BatchCheckLayerAvailability ecr:GetDownloadUrlForLayer ecr:BatchGetImage ecr:BatchImportUpstreamImage"),
    m("/", "AmazonEC2ContainerRegistryReadOnly", "ecr:GetAuthorizationToken ecr:BatchCheckLayerAvailability ecr:GetDownloadUrlForLayer ecr:GetRepositoryPolicy ecr:DescribeRepositories ecr:ListImages ecr:DescribeImages ecr:BatchGetImage ecr:GetLifecyclePolicy ecr:GetLifecyclePolicyPreview ecr:ListTagsForResource ecr:DescribeImageScanFindings"),
    m(SERVICE_ROLE, "AmazonEC2ContainerServiceforEC2Role", "ec2:DescribeTags ecs:CreateCluster ecs:DeregisterContainerInstance ecs:DiscoverPollEndpoint ecs:Poll ecs:RegisterContainerInstance ecs:StartTelemetrySession ecs:UpdateContainerInstancesState ecs:Submit* ecr:GetAuthorizationToken ecr:BatchCheckLayerAvailability ecr:GetDownloadUrlForLayer ecr:BatchGetImage logs:CreateLogStream logs:PutLogEvents"),
    m("/", "AmazonEC2FullAccess", "ec2:* elasticloadbalancing:* cloudwatch:* autoscaling:*"),
    m("/", "AmazonEC2ReadOnlyAccess", "ec2:Describe* ec2:Get* elasticloadbalancing:Describe* cloudwatch:ListMetrics cloudwatch:GetMetricStatistics cloudwatch:Describe* autoscaling:Describe*"),
    m("/", "AmazonECS_FullAccess", "ecs:* application-autoscaling:* autoscaling:Describe* cloudformation:* cloudwatch:* ec2:Describe* elasticloadbalancing:* events:* iam:ListRoles iam:PassRole logs:CreateLogGroup logs:DescribeLogGroups logs:FilterLogEvents servicediscovery:*"),
    m(SERVICE_ROLE, "AmazonECSTaskExecutionRolePolicy", "ecr:GetAuthorizationToken ecr:BatchCheckLayerAvailability ecr:GetDownloadUrlForLayer ecr:BatchGetImage logs:CreateLogStream logs:PutLogEvents"),
    m("/", "AmazonEKSClusterPolicy", "autoscaling:Describe* autoscaling:UpdateAutoScalingGroup ec2:* elasticloadbalancing:* iam:CreateServiceLinkedRole kms:DescribeKey"),
    m("/", "AmazonEKSFargatePodExecutionRolePolicy", "ecr:GetAuthorizationToken ecr:BatchCheckLayerAvailability ecr:GetDownloadUrlForLayer ecr:BatchGetImage"),
    m("/", "AmazonEKSServicePolicy", "ec2:CreateNetworkInterface ec2:DeleteNetworkInterface ec2:DescribeInstances ec2:DescribeNetworkInterfaces ec2:DescribeSubnets eks:UpdateClusterVersion logs:CreateLogStream logs:PutLogEvents"),
    m("/", "AmazonEKSVPCResourceController", "ec2:CreateNetworkInterface ec2:DescribeNetworkInterfaces ec2:AttachNetworkInterface ec2:DetachNetworkInterface ec2:DeleteNetworkInterface ec2:AssignPrivateIpAddresses ec2:UnassignPrivateIpAddresses"),
    m("/", "AmazonEKSWorkerNodePolicy", "ec2:DescribeInstances ec2:DescribeInstanceTypes ec2:DescribeRouteTables ec2:DescribeSecurityGroups ec2:DescribeSubnets ec2:DescribeVolumes ec2:DescribeVolumesModifications ec2:DescribeVpcs eks:DescribeCluster eks-auth:AssumeRoleForPodIdentity"),
    m("/", "AmazonEKS_CNI_Policy", "ec2:AssignPrivateIpAddresses ec2:AttachNetworkInterface ec2:CreateNetworkInterface ec2:DeleteNetworkInterface ec2:DescribeInstances ec2:DescribeTags ec2:DescribeNetworkInterfaces ec2:DescribeInstanceTypes ec2:DescribeSubnets ec2:DetachNetworkInterface ec2:ModifyNetworkInterfaceAttribute ec2:UnassignPrivateIpAddresses ec2:CreateTags"),
    m("/", "AmazonElastiCacheFullAccess", "elasticache:* ec2:Describe* cloudwatch:GetMetricStatistics sns:ListTopics"),
    m("/", "AmazonEventBridgeFullAccess", "events:* schemas:* scheduler:* pipes:*"),
    m("/", "AmazonEventBridgeReadOnlyAccess", "events:Describe* events:List* events:TestEventPattern schemas:Describe* schemas:List* scheduler:Get* scheduler:List* pipes:Describe* pipes:List*"),
    m("/", "AmazonKinesisFirehoseFullAccess", "firehose:*"),
    m("/", "AmazonKinesisFullAccess", "kinesis:*"),
    m("/", "AmazonKinesisReadOnlyAccess", "kinesis:Get* kinesis:List* kinesis:Describe*"),
    m("/", "AmazonMSKFullAccess", "kafka:* ec2:Describe* logs:* s3:GetBucketPolicy firehose:TagDeliveryStream"),
    m("/", "AmazonOpenSearchServiceFullAccess", "es:*"),
    m("/", "AmazonOpenSearchServiceReadOnlyAccess", "es:Describe* es:List* es:Get*"),
    m("/", "AmazonRDSFullAccess", "rds:* application-autoscaling:* cloudwatch:DescribeAlarms cloudwatch:GetMetricStatistics cloudwatch:PutMetricAlarm ec2:Describe* sns:ListTopics logs:DescribeLogStreams logs:GetLogEvents"),
    m("/", "AmazonRDSReadOnlyAccess", "rds:Describe* rds:ListTagsForResource ec2:Describe* cloudwatch:GetMetricStatistics logs:DescribeLogStreams logs:GetLogEvents"),
    m("/", "AmazonRoute53FullAccess", "route53:* route53domains:* cloudfront:ListDistributions elasticloadbalancing:DescribeLoadBalancers s3:ListBucket s3:GetBucketLocation"),
    m("/", "AmazonRoute53ReadOnlyAccess", "route53:Get* route53:List* route53:TestDNSAnswer"),
    m("/", "AmazonS3FullAccess", "s3:* s3-object-lambda:*"),
    m("/", "AmazonS3ReadOnlyAccess", "s3:Get* s3:List* s3:Describe* s3-object-lambda:Get* s3-object-lambda:List*"),
    m("/", "AmazonSESFullAccess", "ses:*"),
    m("/", "AmazonSESReadOnlyAccess", "ses:Get* ses:List* ses:BatchGetMetricData"),
    m("/", "AmazonSNSFullAccess", "sns:*"),
    m("/", "AmazonSNSReadOnlyAccess", "sns:GetTopicAttributes sns:List*"),
    m("/", "AmazonSQSFullAccess", "sqs:*"),
    m("/", "AmazonSQSReadOnlyAccess", "sqs:GetQueueAttributes sqs:GetQueueUrl sqs:ListDeadLetterSourceQueues sqs:ListQueues sqs:ListMessageMoveTasks sqs:ListQueueTags"),
    m("/", "AmazonSSMFullAccess", "ssm:* ds:CreateComputer ds:DescribeDirectories ec2:DescribeInstanceStatus cloudwatch:PutMetricData logs:*"),
    m("/", "AmazonSSMManagedInstanceCore", "ssm:DescribeAssociation ssm:GetDeployablePatchSnapshotForInstance ssm:GetDocument ssm:DescribeDocument ssm:GetManifest ssm:GetParameter ssm:GetParameters ssm:ListAssociations ssm:ListInstanceAssociations ssm:PutInventory ssm:PutComplianceItems ssm:PutConfigurePackageResult ssm:UpdateAssociationStatus ssm:UpdateInstanceAssociationStatus ssm:UpdateInstanceInformation ssmmessages:* ec2messages:*"),
    m("/", "AmazonSSMReadOnlyAccess", "ssm:Describe* ssm:Get* ssm:List*"),
    m("/", "AmazonVPCFullAccess", "ec2:*"),
    m("/", "AmazonVPCReadOnlyAccess", "ec2:Describe*"),
    m(JOB, "Billing", "aws-portal:* budgets:* ce:* cur:* account:GetAccountInformation"),
    m("/", "CloudFrontFullAccess", "cloudfront:* cloudfront-keyvaluestore:* s3:ListAllMyBuckets acm:ListCertificates iam:ListServerCertificates wafv2:ListWebACLs wafv2:GetWebACL"),
    m("/", "CloudFrontReadOnlyAccess", "cloudfront:Describe* cloudfront:Get* cloudfront:List* cloudfront-keyvaluestore:Describe* cloudfront-keyvaluestore:Get* cloudfront-keyvaluestore:List* iam:ListServerCertificates"),
    m("/", "CloudWatchAgentServerPolicy", "cloudwatch:PutMetricData ec2:DescribeVolumes ec2:DescribeTags logs:PutLogEvents logs:PutRetentionPolicy logs:DescribeLogStreams logs:DescribeLogGroups logs:CreateLogStream logs:CreateLogGroup xray:PutTraceSegments xray:PutTelemetryRecords xray:GetSamplingRules xray:GetSamplingTargets xray:GetSamplingStatisticSummaries ssm:GetParameter"),
    m("/", "CloudWatchFullAccess", "cloudwatch:* logs:* sns:* autoscaling:Describe* iam:GetPolicy iam:GetPolicyVersion iam:GetRole"),
    m("/", "CloudWatchLogsFullAccess", "logs:* cloudwatch:GenerateQuery"),
    m("/", "CloudWatchLogsReadOnlyAccess", "logs:Describe* logs:Get* logs:List* logs:StartQuery logs:StopQuery logs:TestMetricFilter logs:FilterLogEvents logs:StartLiveTail logs:StopLiveTail"),
    m("/", "CloudWatchReadOnlyAccess", "cloudwatch:BatchGet* cloudwatch:Describe* cloudwatch:Get* cloudwatch:List* logs:Get* logs:List* logs:StartQuery logs:StopQuery logs:Describe* logs:TestMetricFilter logs:FilterLogEvents sns:Get* sns:List* autoscaling:Describe*"),
    m("/", "IAMFullAccess", "iam:* organizations:DescribeAccount organizations:DescribeOrganization organizations:DescribeOrganizationalUnit organizations:DescribePolicy organizations:ListChildren organizations:ListParents organizations:ListPoliciesForTarget organizations:ListRoots organizations:ListPolicies organizations:ListTargetsForPolicy"),
    m("/", "IAMReadOnlyAccess", "iam:GenerateCredentialReport iam:GenerateServiceLastAccessedDetails iam:Get* iam:List* iam:SimulateCustomPolicy iam:SimulatePrincipalPolicy"),
    m("/", "IAMUserChangePassword", "iam:ChangePassword iam:GetAccountPasswordPolicy"),
    m("/", "PowerUserAccess", ""),
    m("/", "ReadOnlyAccess", "*:Get* *:List* *:Describe* *:Head* *:BatchGet*"),
    m("/", "SecretsManagerReadWrite", "secretsmanager:* cloudformation:CreateChangeSet cloudformation:DescribeChangeSet cloudformation:DescribeStackResource cloudformation:DescribeStacks cloudformation:ExecuteChangeSet ec2:DescribeSecurityGroups ec2:DescribeSubnets ec2:DescribeVpcs kms:DescribeKey kms:ListAliases kms:ListKeys lambda:ListFunctions rds:DescribeDBClusters rds:DescribeDBInstances tag:GetResources"),
    m("/", "SecurityAudit", "*:Get* *:List* *:Describe*"),
    m(JOB, "ViewOnlyAccess", "*:List* *:Describe*"),
];

pub fn find(name: &str) -> Option<&'static Managed> {
    ALL.iter().find(|p| p.name == name)
}

impl Managed {
    pub fn arn(&self) -> String {
        format!("arn:aws:iam::aws:policy{}{}", self.path, self.name)
    }

    pub fn document(&self) -> Value {
        if self.name == "PowerUserAccess" {
            return json!({"Version": "2012-10-17", "Statement": [
                {"Effect": "Allow", "NotAction": ["iam:*", "organizations:*", "account:*"], "Resource": "*"},
                {"Effect": "Allow", "Action": ["iam:CreateServiceLinkedRole", "iam:DeleteServiceLinkedRole", "iam:ListRoles", "organizations:DescribeOrganization"], "Resource": "*"}
            ]});
        }
        let actions: Vec<&str> = self.actions.split(' ').collect();
        let actions = match actions.as_slice() {
            [one] => json!(one),
            many => json!(many),
        };
        json!({"Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": actions, "Resource": "*"}]})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_unique_and_every_policy_allows_something() {
        let mut names: Vec<&str> = ALL.iter().map(|p| p.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), ALL.len());
        for p in ALL.iter().filter(|p| p.name != "PowerUserAccess") {
            assert!(
                p.actions.split(' ').all(|a| a == "*" || a.contains(':')),
                "{}",
                p.name
            );
        }
    }
}
