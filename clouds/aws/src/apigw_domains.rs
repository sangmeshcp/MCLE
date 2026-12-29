//! Custom domain names, which both API Gateway facades read and write.

/// One record per domain name, keyed `{account}/{region}/{domain}`: the certificate, endpoint
/// type and the mappings from a base path to an API and stage.
pub const DOMAINS_NS: &str = "apigw-domains";
/// VPC links, keyed `{account}/{region}/{id}`.
pub const VPC_LINKS_NS: &str = "apigw-vpclinks";
/// The key of the mapping that takes every path.
pub const ROOT_MAPPING: &str = "(none)";

/// The zone of regional endpoints in us-east-1; MCLE reports it for every region.
pub const REGIONAL_ZONE: &str = "Z1UJRXOUMOOFQ8";
/// The zone of every CloudFront distribution.
pub const EDGE_ZONE: &str = "Z2FDTNDATAQYW2";
