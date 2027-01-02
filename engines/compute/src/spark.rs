//! What the Spark services of the clouds share: reading `spark-submit` arguments and running one
//! application in the plain Apache Spark image, whose `s3://` paths reach MCLE's object storage
//! only where the image holds the Hadoop S3 connector.

use crate::staged::{Staged, MAX_STAGED};
use crate::{app, ContainerDef};
use mcle_sdk::traits::ImageRef;
use std::collections::{BTreeMap, HashMap};

/// The image of the Docker Official Images `spark` repository that runs applications.
pub const DEFAULT_IMAGE: &str = "spark:3.5.10-python3";
const SUBMIT: &str = "/opt/spark/bin/spark-submit";
const FILES: &str = "/opt/mcle/files";

/// The image to run, which `MCLE_SPARK_IMAGE` replaces.
pub fn image() -> String {
    std::env::var("MCLE_SPARK_IMAGE")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_IMAGE.to_string())
}

/// Options of `spark-submit` that take no value.
const FLAGS: [&str; 5] = [
    "--verbose",
    "--supervise",
    "--help",
    "--version",
    "--usage-error",
];

/// One application to submit.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Submit {
    /// `--name value` pairs passed on as they are.
    pub options: Vec<(String, String)>,
    pub flags: Vec<String>,
    pub jars: Vec<String>,
    pub py_files: Vec<String>,
    pub files: Vec<String>,
    pub application: String,
    pub args: Vec<String>,
}

fn list(value: &str) -> impl Iterator<Item = String> + '_ {
    value
        .split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

impl Submit {
    /// Reads the arguments that follow `spark-submit`. The master and deploy mode are dropped:
    /// an application runs in one container. What would download is refused.
    pub fn parse(args: &[String]) -> Result<Submit, String> {
        let mut out = Submit::default();
        let mut it = args.iter();
        while let Some(a) = it.next() {
            if !a.starts_with('-') {
                out.application = a.clone();
                out.args = it.cloned().collect();
                break;
            }
            if FLAGS.contains(&a.as_str()) {
                out.flags.push(a.clone());
                continue;
            }
            let (name, value) = match a.split_once('=') {
                Some((n, v)) if n.starts_with("--") => (n.to_string(), v.to_string()),
                _ => {
                    let value = it.next().ok_or_else(|| format!("{a} needs a value"))?;
                    (a.clone(), value.clone())
                }
            };
            out.option(&name, value)?;
        }
        if out.application.is_empty() {
            return Err("spark-submit was given no application".into());
        }
        Ok(out)
    }

    fn option(&mut self, name: &str, value: String) -> Result<(), String> {
        match name {
            "--packages" | "--repositories" => {
                return Err(format!(
                    "{name} downloads from the internet, which MCLE does not do; give the jars \
                     with --jars from S3"
                ))
            }
            "--master" | "--deploy-mode" => {}
            "--jars" => self.jars.extend(list(&value)),
            "--py-files" => self.py_files.extend(list(&value)),
            "--files" => self.files.extend(list(&value)),
            "--archives" => return Err("MCLE does not unpack --archives".into()),
            "--conf" | "-c" => {
                if value.starts_with("spark.jars.packages=") {
                    return Err("spark.jars.packages downloads from the internet".into());
                }
                self.options.push(("--conf".into(), value));
            }
            _ => self.options.push((name.to_string(), value)),
        }
        Ok(())
    }

    /// Every file the submission names by a URI MCLE must fetch first, once each.
    pub fn remote(&self, is_remote: impl Fn(&str) -> bool) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let named = std::iter::once(&self.application)
            .chain(&self.jars)
            .chain(&self.py_files)
            .chain(&self.files);
        for uri in named {
            if is_remote(uri) && !out.contains(uri) {
                out.push(uri.clone());
            }
        }
        out
    }
}

/// The bucket and key of an `s3://`, `s3a://` or `s3n://` URI.
pub fn s3_uri(uri: &str) -> Option<(&str, &str)> {
    ["s3://", "s3a://", "s3n://"]
        .iter()
        .find_map(|p| uri.strip_prefix(p))
        .and_then(|rest| rest.split_once('/'))
        .filter(|(b, k)| !b.is_empty() && !k.is_empty())
}

/// An application ready to run: its container and the files that stay while it does.
pub struct Application {
    pub container: ContainerDef,
    pub staged: Staged,
}

/// Puts the fetched files beside the application and builds the container that submits it.
/// `fetched` holds the content of each URI [`Submit::remote`] named. `env` gives the container
/// its credentials and, in `AWS_ENDPOINT_URL`, where object storage is.
pub fn application(
    submit: &Submit,
    fetched: &HashMap<String, Vec<u8>>,
    env: BTreeMap<String, String>,
    memory_mb: u32,
) -> Result<Application, String> {
    let staged = Staged::new()?;
    let total: usize = fetched.values().map(Vec::len).sum();
    if total > MAX_STAGED {
        return Err(format!(
            "the application's files are over {MAX_STAGED} bytes together"
        ));
    }
    let mut local: HashMap<&str, String> = HashMap::new();
    for (n, (uri, content)) in fetched.iter().enumerate() {
        let name = uri
            .rsplit('/')
            .next()
            .filter(|n| {
                !n.is_empty()
                    && n.chars()
                        .all(|c| c.is_ascii_alphanumeric() || "._-+".contains(c))
                    && !n.starts_with('.')
            })
            .ok_or_else(|| format!("{uri} does not end in a file name MCLE can use"))?;
        // Each in its own directory, so that equal names do not meet.
        staged.write("files", &format!("{n}/{name}"), content)?;
        local.insert(uri, format!("{FILES}/{n}/{name}"));
    }
    let at = |uri: &String| {
        local
            .get(uri.as_str())
            .cloned()
            .unwrap_or_else(|| uri.clone())
    };
    let mut args: Vec<String> = Vec::new();
    for (k, v) in &submit.options {
        args.push(k.clone());
        args.push(v.clone());
    }
    args.extend(submit.flags.iter().cloned());
    for (flag, uris) in [
        ("--jars", &submit.jars),
        ("--py-files", &submit.py_files),
        ("--files", &submit.files),
    ] {
        if !uris.is_empty() {
            args.push(flag.into());
            args.push(uris.iter().map(at).collect::<Vec<_>>().join(","));
        }
    }
    args.push(at(&submit.application));
    args.extend(submit.args.iter().cloned());

    // The script is fixed and every value of a request is a positional argument of its own. The
    // endpoint is read inside the container, where MCLE has another address.
    let script = format!(
        "exec {SUBMIT} --master 'local[*]' --deploy-mode client \
         --conf spark.hadoop.fs.s3.impl=org.apache.hadoop.fs.s3a.S3AFileSystem \
         --conf spark.hadoop.fs.s3n.impl=org.apache.hadoop.fs.s3a.S3AFileSystem \
         --conf spark.hadoop.fs.s3a.path.style.access=true \
         --conf spark.hadoop.fs.s3a.connection.ssl.enabled=false \
         --conf \"spark.hadoop.fs.s3a.endpoint=$AWS_ENDPOINT_URL\" \"$@\""
    );
    let reference = ImageRef {
        reference: image(),
        auth: None,
    };
    let mut container = app::container(
        "spark",
        reference,
        vec!["/bin/sh".into(), "-c".into(), script, "spark-submit".into()],
        args,
        env,
        app::limits(u64::from(memory_mb) << 20, 0.0),
    );
    container.mounts = vec![staged.mount("files", FILES, true)?];
    Ok(Application { container, staged })
}

/// What to add to a failure's reason when the log shows what the plain image lacks.
pub fn hint(output: &str) -> Option<&'static str> {
    if output.contains("S3AFileSystem") && output.contains("ClassNotFoundException") {
        return Some(
            "The Spark image has no Hadoop S3 connector, so the application cannot read or write \
             s3:// paths. Set MCLE_SPARK_IMAGE to an image that has hadoop-aws.",
        );
    }
    if output.contains("No module named 'boto3'") {
        return Some("The Spark image has no boto3. Set MCLE_SPARK_IMAGE to an image that has it.");
    }
    if output.contains("No module named 'awsglue'") {
        return Some(
            "AWS Glue's Python library (awsglue) is not available in MCLE; only plain Spark and \
             Python run.",
        );
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn arguments_are_split_at_the_application() {
        let s = Submit::parse(&args(
            "--deploy-mode cluster --class a.B --conf k=v --jars s3://b/j.jar,s3://b/k.jar \
             s3://b/app.jar --deploy-mode x",
        ))
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(s.application, "s3://b/app.jar");
        assert_eq!(s.args, ["--deploy-mode", "x"]);
        assert_eq!(s.jars.len(), 2);
        assert_eq!(s.options.len(), 2);
        assert!(Submit::parse(&args("--packages a:b:1 x.py")).is_err());
        assert!(Submit::parse(&args("--verbose")).is_err());
    }

    #[test]
    fn s3_uris() {
        assert_eq!(s3_uri("s3a://b/k/x.py"), Some(("b", "k/x.py")));
        assert_eq!(s3_uri("s3://b"), None);
        assert_eq!(s3_uri("local:///x"), None);
    }
}
