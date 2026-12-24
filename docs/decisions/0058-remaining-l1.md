# 0058: Operations of core services left at L1

L2 means the operation behaves like the real service and an official SDK test proves it. These
stay at L1:

| Operations | Why |
|---|---|
| `aws/rds` `DescribeDBParameters`, `DescribeDBClusterParameters` | Only parameters the user set are returned. AWS also returns the engine's whole catalogue, which MCLE does not have. |
