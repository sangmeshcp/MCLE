//! Aggregators and the authorizations to aggregate. No data is collected.

use crate::{bad_value, error, location, page, tags_of, text, Config, Record};
use mcle_sdk::{CloudError, RequestContext};
use serde_json::{json, Value};

fn account_id(v: &str) -> bool {
    v.len() == 12 && v.bytes().all(|c| c.is_ascii_digit())
}

fn no_aggregator(name: &str) -> CloudError {
    error(
        "NoSuchConfigurationAggregatorException",
        format!("The configuration aggregator {name} does not exist."),
    )
}

impl Config {
    pub(crate) fn put_aggregator(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let name = text(&b["ConfigurationAggregatorName"]);
        let named = (1..=256).contains(&name.len())
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c));
        if !named {
            return Err(bad_value("the aggregator name is letters, digits, _ and -"));
        }
        if !b["OrganizationAggregationSource"].is_null() {
            return Err(error(
                "NoAvailableOrganizationException",
                "MCLE does not model organization aggregators",
            ));
        }
        let sources = b["AccountAggregationSources"]
            .as_array()
            .filter(|s| s.len() == 1)
            .ok_or_else(|| bad_value("give one account aggregation source"))?;
        let source = &sources[0];
        let accounts = source["AccountIds"].as_array();
        if !accounts.is_some_and(|a| !a.is_empty() && a.iter().all(|a| account_id(text(a)))) {
            return Err(bad_value("AccountIds holds 12-digit account IDs"));
        }
        let regions = source["AwsRegions"]
            .as_array()
            .is_some_and(|r| !r.is_empty());
        if regions == (source["AllAwsRegions"] == true) {
            return Err(bad_value("give either AwsRegions or AllAwsRegions"));
        }
        let tags = tags_of(&b["Tags"])?;

        let _guard = self.lock();
        let (account, region) = location(ctx);
        let now = self.now();
        let mut record = match self.get(ctx, "aggregator", name) {
            Some(r) => r,
            None => {
                let id = self.host.ids.alnum(8).to_lowercase();
                Record {
                    view: json!({
                        "ConfigurationAggregatorName": name,
                        "ConfigurationAggregatorArn": format!(
                            "arn:aws:config:{region}:{account}:config-aggregator/config-aggregator-{id}"),
                        "CreationTime": now,
                    }),
                    tags,
                    extra: Value::Null,
                }
            }
        };
        record.view["AccountAggregationSources"] = b["AccountAggregationSources"].clone();
        record.view["LastUpdatedTime"] = json!(now);
        if !b["AggregatorFilters"].is_null() {
            record.view["AggregatorFilters"] = b["AggregatorFilters"].clone();
        }
        self.put(ctx, "aggregator", name, &record)?;
        Ok(json!({ "ConfigurationAggregator": record.view }))
    }

    pub(crate) fn describe_aggregators(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let mut all = self.all(ctx, "aggregator");
        let names: Vec<&str> = b["ConfigurationAggregatorNames"]
            .as_array()
            .into_iter()
            .flatten()
            .map(text)
            .collect();
        if !names.is_empty() {
            for n in &names {
                if !all.iter().any(|(have, _)| have == n) {
                    return Err(no_aggregator(n));
                }
            }
            all.retain(|(n, _)| names.contains(&n.as_str()));
        }
        let (list, next) = page(all, &b["Limit"], &b["NextToken"], 100)?;
        let mut out = json!({"ConfigurationAggregators":
            list.into_iter().map(|r| r.view).collect::<Vec<_>>()});
        if let Some(n) = next {
            out["NextToken"] = json!(n);
        }
        Ok(out)
    }

    pub(crate) fn delete_aggregator(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let name = text(&b["ConfigurationAggregatorName"]);
        self.delete(ctx, "aggregator", name)
            .ok_or_else(|| no_aggregator(name))?;
        Ok(json!({}))
    }

    fn authorized(b: &Value) -> Result<(&str, &str), CloudError> {
        let account = text(&b["AuthorizedAccountId"]);
        let region = text(&b["AuthorizedAwsRegion"]);
        match account_id(account) && !region.is_empty() && region.len() <= 64 {
            true => Ok((account, region)),
            false => Err(bad_value(
                "give a 12-digit AuthorizedAccountId and an AuthorizedAwsRegion",
            )),
        }
    }

    pub(crate) fn put_authorization(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let (other, there) = Self::authorized(b)?;
        let tags = tags_of(&b["Tags"])?;
        let key = format!("{other}:{there}");
        let _guard = self.lock();
        let (account, region) = location(ctx);
        let record = match self.get(ctx, "authorization", &key) {
            Some(r) => r,
            None => {
                let r = Record {
                    view: json!({
                        "AggregationAuthorizationArn": format!(
                            "arn:aws:config:{region}:{account}:aggregation-authorization/{other}/{there}"),
                        "AuthorizedAccountId": other, "AuthorizedAwsRegion": there,
                        "CreationTime": self.now(),
                    }),
                    tags,
                    extra: Value::Null,
                };
                self.put(ctx, "authorization", &key, &r)?;
                r
            }
        };
        Ok(json!({ "AggregationAuthorization": record.view }))
    }

    pub(crate) fn describe_authorizations(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let (list, next) = page(
            self.all(ctx, "authorization"),
            &b["Limit"],
            &b["NextToken"],
            100,
        )?;
        let mut out = json!({"AggregationAuthorizations":
            list.into_iter().map(|r| r.view).collect::<Vec<_>>()});
        if let Some(n) = next {
            out["NextToken"] = json!(n);
        }
        Ok(out)
    }

    pub(crate) fn delete_authorization(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let (other, there) = Self::authorized(b)?;
        let _guard = self.lock();
        self.delete(ctx, "authorization", &format!("{other}:{there}"));
        Ok(json!({}))
    }
}
