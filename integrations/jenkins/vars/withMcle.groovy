// `withMcle { sh 'pytest' }`: runs the block against a private MCLE, then writes a report and
// stops it. Options: version, args, strict ('L1' or 'L2'), ref, scriptUrl, artifacts (false
// to keep the report out of the build's artifacts).
def call(Map options = [:], Closure body) {
    def dir = "${env.WORKSPACE_TMP ?: env.WORKSPACE}/mcle-${env.BUILD_NUMBER ?: 'local'}-${UUID.randomUUID()}"
    def ref = options.ref ?: 'main'
    def url = options.scriptUrl ?: "https://raw.githubusercontent.com/sangmeshcp/MCLE/${ref}/integrations/mcle-ci.sh"
    // The settings reach the shell as variables, never as part of a script.
    withEnv([
        "MCLE_CI_DIR=${dir}",
        "MCLE_CI_SCRIPT_URL=${url}",
        "MCLE_CI_REF=${ref}",
        "MCLE_CI_VERSION=${options.version ?: 'latest'}",
        "MCLE_CI_ARGS=${options.args ?: ''}",
        "MCLE_CI_STRICT=${options.strict ?: ''}",
    ]) {
        sh 'mkdir -p "$MCLE_CI_DIR" && curl -fsSL -o "$MCLE_CI_DIR/mcle-ci.sh" "$MCLE_CI_SCRIPT_URL"'
        sh 'sh "$MCLE_CI_DIR/mcle-ci.sh" start'
        def status = 0
        try {
            def variables = readFile("${dir}/env").readLines().findAll { it.contains('=') }
            withEnv(variables + ["NO_PROXY=localhost,127.0.0.1${env.NO_PROXY ? ',' + env.NO_PROXY : ''}"]) {
                body()
            }
        } finally {
            status = sh(returnStatus: true, script: 'sh "$MCLE_CI_DIR/mcle-ci.sh" report mcle-report')
            sh 'sh "$MCLE_CI_DIR/mcle-ci.sh" stop'
            if (options.artifacts != false) {
                archiveArtifacts artifacts: 'mcle-report/*', allowEmptyArchive: true
            }
        }
        if (status != 0) {
            error "MCLE report failed with exit code ${status}"
        }
    }
}
