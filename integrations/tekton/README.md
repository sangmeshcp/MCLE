# MCLE in Tekton

[mcle-task.yaml](mcle-task.yaml) is a `Task` that starts MCLE, runs your script against it, writes
a report to `mcle-report/` in the workspace and stops it. **Not yet run on a Tekton cluster.**
Its step script is run outside a cluster by
[connectors_test.sh](../test/connectors_test.sh).

```sh
kubectl apply -f https://raw.githubusercontent.com/sangmeshcp/MCLE/main/integrations/tekton/mcle-task.yaml
```

```yaml
- name: test
  taskRef:
    name: mcle
  workspaces:
    - name: source
      workspace: shared
  params:
    - name: image
      value: python:3.13
    - name: script
      value: pip install -r requirements.txt && pytest
    - name: strict
      value: L1
```

The step needs network access to GitHub to download MCLE.
