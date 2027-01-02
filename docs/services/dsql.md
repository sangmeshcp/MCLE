# Aurora DSQL

Clusters, their policies and tags, for code and Terraform that manage DSQL. They are records:
**there is no database**, so a cluster has no endpoint and nothing can connect to it.

Deletion protection is on unless a cluster is created with it off. Cluster policies are stored
and not enforced. Multi-Region clusters are refused and change data capture streams are absent.
