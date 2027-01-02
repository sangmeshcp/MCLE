# Elemental MediaConvert

Queues, presets, job templates, tags and the input policy, for code and Terraform that set up
MediaConvert. They are records: **nothing is transcoded**, and jobs are not implemented.

The `Default` queue exists in every account. Preset and template settings are returned as sent
and not validated. `DescribeEndpoints` answers MCLE's own address.
