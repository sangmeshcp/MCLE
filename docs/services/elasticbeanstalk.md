# Elastic Beanstalk

Applications, application versions, configuration templates, environments and their tags, for
code and Terraform that manage Beanstalk. They are records: **nothing is launched**.

An environment is `Ready` at once with health `Grey` and no data, no CNAME or endpoint, no
resources and no events. `DescribeConfigurationSettings` lists the options that were set.

## Differences from AWS

- Option names and values, solution stack names and source bundles are not checked.
- Source and image builds, bundle processing, version lifecycle rules, `DeleteSourceBundle`,
  platform listings and `CNAMEPrefix` are refused or absent.
