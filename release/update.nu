use common.nu [checked release-tag root tagged-versions]

def main [target?: string] {
    error make --unspanned {msg: $"unknown update target '($target | default '')'; use: just update local-version [--version=X.Y.Z]"}
}

# Rebuild a release tag from this checkout, install it and stop the old server.
@example 'install the newest local release tag' { just update local-version }
@example 'install a specific tagged version' { just update local-version --version=0.1.0 }
def "main local-version" [
    --version: string  # X.Y.Z with a local nui-neon-X.Y.Z tag; defaults to the newest.
] {
    cd $root
    let versions = checked git tag --list 'nui-neon-*' | lines | tagged-versions
    if ($versions | is-empty) {
        error make --unspanned {msg: "no nui-neon-X.Y.Z tags in this checkout; run `git fetch --tags`"}
    }
    let version = $version | default ($versions | last)
    let tag = release-tag $version
    if $version not-in $versions {
        error make --unspanned {msg: $"no local tag ($tag); available: ($versions | str join ', ')"}
    }
    let install = [$env.CARGO_INSTALL_ROOT? $env.CARGO_HOME? ('~/.cargo' | path expand)] | compact --empty | first | path expand
    let binary = $install | path join bin nui-neon
    let work = $root | path join target local-version
    let source = $work | path join source
    let archive = $work | path join source.tar
    rm --recursive --force $source
    mkdir $source
    checked git archive --format=tar --output $archive $tag
    checked tar -xf $archive -C $source
    rm $archive
    if (open ($source | path join Cargo.toml) | get package.version) != $version {
        error make --unspanned {msg: $"($tag) does not contain package version ($version)"}
    }

    print $"Rebuild ($tag) and install it as ($binary)."
    try {
        ^cargo install --locked --force --path $source --root $install --target-dir ($work | path join build)
    } catch {
        error make --unspanned {msg: $"building ($tag) failed; the installed binary and running servers are unchanged"}
    }
    let actual = checked $binary --version
    if $actual != $"nui-neon ($version)" {
        error make --unspanned {msg: $"($binary) reports '($actual)', expected nui-neon ($version)"}
    }
    if ($env.NUI_NEON_STATE? | is-not-empty) {
        print $"($actual) installed. Old servers still run: outside nui-neon panes, run `nui-neon kill --apply`."
        return
    }
    try {
        print (checked $binary kill --apply)
    } catch {|error|
        error make --unspanned {msg: $"($actual) installed, but stopping the old server failed; run `nui-neon kill --apply`.\n($error.msg)"}
    }
    print $"($actual) installed; the next attach starts its server."
}
