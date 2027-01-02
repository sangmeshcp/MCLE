# Lake Formation

MCLE keeps data lake settings, registered locations and permission grants on the catalog,
databases, tables, columns and data locations, so Terraform and SDK set-up works.

Nothing enforces them: Glue, Athena, S3 and IAM decisions do not consult a grant. LF-tags, data
cells filters, grant conditions, federation and temporary credentials are refused.

```python
lf = boto3.client("lakeformation", endpoint_url="http://localhost:4700")
lf.grant_permissions(
    Principal={"DataLakePrincipalIdentifier": role_arn},
    Resource={"Database": {"Name": "sales"}},
    Permissions=["CREATE_TABLE"])
```
