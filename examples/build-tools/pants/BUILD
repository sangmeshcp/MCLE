# `pants run :test`. A run goal is never cached, which suits a test against live state.
run_shell_command(
    name="test",
    command="mcle run --port 0 --kafka-port 0 --strict=L1 -- ../check.sh",
    workdir=".",
)
