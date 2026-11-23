# Attach build files and a checksum list to an existing draft for this workflow commit.
param(
  [Parameter(Mandatory)][string]$Tag,
  [Parameter(Mandatory)][string]$Commit,
  [Parameter(Mandatory)][string]$Group,
  [Parameter(Mandatory)][string[]]$Files
)
$ErrorActionPreference = "Stop"
if ($Tag -notmatch "^[A-Za-z0-9][A-Za-z0-9._/-]*$") { throw "Invalid draft release tag" }
$release = gh release view $Tag --repo $env:GITHUB_REPOSITORY --json isDraft,targetCommitish
if ($LASTEXITCODE) { throw "Could not find the draft preview release" }
$release = $release | ConvertFrom-Json
if (-not $release.isDraft -or $release.targetCommitish -ne $Commit) {
  throw "The preview destination must be a draft release targeting this build's exact commit"
}
$assets = @($Files | ForEach-Object { (Get-Item -LiteralPath $_).FullName } | Sort-Object)
if ($assets.Count -eq 0) { throw "No preview files were built" }
$manifest = Join-Path $env:RUNNER_TEMP "SHA256SUMS-$Group.txt"
$assets | ForEach-Object {
  "{0}  {1}" -f (Get-FileHash -LiteralPath $_ -Algorithm SHA256).Hash.ToLower(), (Split-Path -Leaf $_)
} | Set-Content -Encoding ascii $manifest
gh release upload $Tag --repo $env:GITHUB_REPOSITORY --clobber @assets $manifest
if ($LASTEXITCODE) { throw "Failed to attach the preview files" }
