//! The fixed model catalog the Bedrock facades share.

/// Geographies of the system-defined inference profiles.
const PROFILE_PREFIXES: [&str; 4] = ["us.", "eu.", "apac.", "global."];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    Anthropic,
    TitanText,
    TitanEmbed,
    Nova,
    Llama,
    /// Mistral 7B and Mixtral, which take a prompt.
    MistralText,
    /// Models `InvokeModel` has no body for here; `Converse` reaches them.
    ChatOnly,
    CohereEmbed,
}

#[derive(Clone, Copy, Debug)]
pub struct Model {
    pub id: &'static str,
    pub name: &'static str,
    pub provider: &'static str,
    pub family: Family,
    /// Has a cross-region inference profile.
    pub profile: bool,
    /// The default embedding size; 0 for a text model.
    pub dimensions: usize,
}

impl Model {
    pub fn is_embedding(&self) -> bool {
        matches!(self.family, Family::TitanEmbed | Family::CohereEmbed)
    }
}

const fn text(
    id: &'static str,
    name: &'static str,
    provider: &'static str,
    family: Family,
    profile: bool,
) -> Model {
    Model {
        id,
        name,
        provider,
        family,
        profile,
        dimensions: 0,
    }
}

const fn embed(
    id: &'static str,
    name: &'static str,
    provider: &'static str,
    family: Family,
    dimensions: usize,
) -> Model {
    Model {
        id,
        name,
        provider,
        family,
        profile: false,
        dimensions,
    }
}

pub static MODELS: &[Model] = &[
    text(
        "anthropic.claude-3-haiku-20240307-v1:0",
        "Claude 3 Haiku",
        "Anthropic",
        Family::Anthropic,
        true,
    ),
    text(
        "anthropic.claude-3-5-haiku-20241022-v1:0",
        "Claude 3.5 Haiku",
        "Anthropic",
        Family::Anthropic,
        true,
    ),
    text(
        "anthropic.claude-3-5-sonnet-20241022-v2:0",
        "Claude 3.5 Sonnet v2",
        "Anthropic",
        Family::Anthropic,
        true,
    ),
    text(
        "anthropic.claude-3-7-sonnet-20250219-v1:0",
        "Claude 3.7 Sonnet",
        "Anthropic",
        Family::Anthropic,
        true,
    ),
    text(
        "anthropic.claude-sonnet-4-20250514-v1:0",
        "Claude Sonnet 4",
        "Anthropic",
        Family::Anthropic,
        true,
    ),
    text(
        "amazon.titan-text-express-v1",
        "Titan Text G1 - Express",
        "Amazon",
        Family::TitanText,
        false,
    ),
    text(
        "amazon.titan-text-lite-v1",
        "Titan Text G1 - Lite",
        "Amazon",
        Family::TitanText,
        false,
    ),
    text(
        "amazon.nova-micro-v1:0",
        "Nova Micro",
        "Amazon",
        Family::Nova,
        true,
    ),
    text(
        "amazon.nova-lite-v1:0",
        "Nova Lite",
        "Amazon",
        Family::Nova,
        true,
    ),
    text(
        "amazon.nova-pro-v1:0",
        "Nova Pro",
        "Amazon",
        Family::Nova,
        true,
    ),
    text(
        "meta.llama3-8b-instruct-v1:0",
        "Llama 3 8B Instruct",
        "Meta",
        Family::Llama,
        false,
    ),
    text(
        "meta.llama3-70b-instruct-v1:0",
        "Llama 3 70B Instruct",
        "Meta",
        Family::Llama,
        false,
    ),
    text(
        "mistral.mistral-7b-instruct-v0:2",
        "Mistral 7B Instruct",
        "Mistral AI",
        Family::MistralText,
        false,
    ),
    text(
        "mistral.mistral-large-2402-v1:0",
        "Mistral Large (24.02)",
        "Mistral AI",
        Family::ChatOnly,
        false,
    ),
    text(
        "cohere.command-r-v1:0",
        "Command R",
        "Cohere",
        Family::ChatOnly,
        false,
    ),
    text(
        "cohere.command-r-plus-v1:0",
        "Command R+",
        "Cohere",
        Family::ChatOnly,
        false,
    ),
    embed(
        "amazon.titan-embed-text-v1",
        "Titan Embeddings G1 - Text",
        "Amazon",
        Family::TitanEmbed,
        1536,
    ),
    embed(
        "amazon.titan-embed-text-v2:0",
        "Titan Text Embeddings V2",
        "Amazon",
        Family::TitanEmbed,
        1024,
    ),
    embed(
        "cohere.embed-english-v3",
        "Embed English",
        "Cohere",
        Family::CohereEmbed,
        1024,
    ),
    embed(
        "cohere.embed-multilingual-v3",
        "Embed Multilingual",
        "Cohere",
        Family::CohereEmbed,
        1024,
    ),
];

/// Whether `id` is written like a cross-region inference profile.
pub fn is_profile_id(id: &str) -> bool {
    PROFILE_PREFIXES.iter().any(|p| id.starts_with(p))
}

/// The geography prefix of a region's system-defined inference profiles.
pub fn geography(region: &str) -> &'static str {
    match region.split('-').next() {
        Some("eu") => "eu",
        Some("ap") => "apac",
        _ => "us",
    }
}

/// The foundation model behind a profile ID that `region` offers: its geography's or a global one.
pub fn profile_in(id: &str, region: &str) -> Option<&'static Model> {
    let geo = id.split('.').next()?;
    profile(id).filter(|_| geo == "global" || geo == geography(region))
}

/// The foundation model a profile ID routes to, in whatever geography.
pub fn profile(id: &str) -> Option<&'static Model> {
    let base = PROFILE_PREFIXES.iter().find_map(|p| id.strip_prefix(p))?;
    MODELS.iter().find(|m| m.profile && m.id == base)
}

/// What a model parameter names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Named<'a> {
    Model(&'a str),
    Profile(&'a str),
}

/// Reads a model ID, a profile ID or the ARN of either, sent to `region` by `account`. IAM
/// judges an ARN as written, so one that does not name the very resource the request reaches
/// is `None`: another region, an account on a foundation model (which has none), another
/// account's profile, or an ID of the other kind.
pub fn named<'a>(named: &'a str, region: &str, account: &str) -> Option<Named<'a>> {
    let by_shape = |id| {
        if is_profile_id(id) {
            Named::Profile(id)
        } else {
            Named::Model(id)
        }
    };
    if !named.starts_with("arn:") {
        return Some(by_shape(named));
    }
    let parts: Vec<&str> = named.splitn(6, ':').collect();
    let ["arn", "aws", "bedrock", r, a, resource] = parts[..] else {
        return None;
    };
    let (kind, id) = resource.split_once('/')?;
    let owner = match (kind, by_shape(id)) {
        ("foundation-model", Named::Model(_)) => "",
        ("inference-profile", Named::Profile(_)) => account,
        _ => return None,
    };
    (r == region && a == owner).then(|| by_shape(id))
}

/// The model a model ID, profile ID or ARN reaches; see [`named`].
pub fn resolve(name: &str, region: &str, account: &str) -> Option<&'static Model> {
    match named(name, region, account)? {
        Named::Model(id) => MODELS.iter().find(|m| m.id == id),
        Named::Profile(id) => profile_in(id, region),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_resolve() {
        let id = "anthropic.claude-3-haiku-20240307-v1:0";
        let of = |name: &str| resolve(name, "us-east-1", "1").map(|m| m.id);
        for name in [
            id.to_string(),
            format!("us.{id}"),
            format!("arn:aws:bedrock:us-east-1::foundation-model/{id}"),
            format!("arn:aws:bedrock:us-east-1:1:inference-profile/us.{id}"),
            format!("global.{id}"),
        ] {
            assert_eq!(of(&name), Some(id), "{name}");
        }
        for name in [
            "x".to_string(),
            "arn:aws:s3:::b/anthropic".to_string(),
            "us.amazon.titan-text-lite-v1".to_string(),
            format!("arn:aws:bedrock:us-west-2::foundation-model/{id}"),
            format!("arn:aws:bedrock:us-east-1:1:foundation-model/{id}"),
            format!("arn:aws:bedrock:us-east-1:2:inference-profile/us.{id}"),
            format!("arn:aws:bedrock:us-east-1::inference-profile/us.{id}"),
            format!("arn:aws:bedrock:us-west-2:1:inference-profile/us.{id}"),
            format!("arn:aws:bedrock:us-east-1::foundation-model/us.{id}"),
            format!("arn:aws:bedrock:us-east-1:1:inference-profile/{id}"),
            format!("eu.{id}"),
            format!("arn:aws:bedrock:us-east-1:1:inference-profile/eu.{id}"),
            format!("arn:aws-cn:bedrock:us-east-1::foundation-model/{id}"),
            format!("arn:aws:bedrock:us-east-1::foundation-model/{id}/x"),
        ] {
            assert_eq!(of(&name), None, "{name}");
        }
    }
}
