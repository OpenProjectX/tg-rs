// GitHub Actions checks out the source and owns the separate deployment job.
@Library('jenkins-pipelines@master') _
if (env.PIPELINE_RUNTIME != 'github-actions') {
    echo 'Build and deployment moved to GitHub Actions.'
    return
}
ciPipeline()
