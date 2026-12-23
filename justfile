name := 'wmde-settings'
appid := 'fun.wmde.Settings'
rootdir := ''
prefix := '/usr'

usrdir := absolute_path(clean(rootdir / prefix))
appdir := usrdir / 'share' / 'applications'
default-schema-target := usrdir / 'share' / 'wmde'
iconsdir := usrdir / 'share' / 'icons' / 'hicolor'

# Installation target paths
bin-dst := usrdir / 'bin' / name
metainfo-dst := usrdir / 'share' / 'metainfo' / appid + '.metainfo.xml'
polkit-actions-dst := usrdir / 'share' / 'polkit-1' / 'actions'
policy-users-dst := polkit-actions-dst / appid + '.Users.policy'
polkit-rules-dst := usrdir / 'share' / 'polkit-1' / 'rules.d' / 'wmde-settings.rules'
# WMDE: the root helper for pacman (optional components, later the system update). Run by
# pkexec, never by a person, so it lives under lib and not on anyone's PATH. The policy
# names this exact path.
helper := 'wmde-pkg-helper'
helper-dst := usrdir / 'lib' / 'wmde' / helper
policy-packages-dst := polkit-actions-dst / appid + '.Packages.policy'
# WMDE: the root helper for QEMU's bridge ACL, run by pkexec like the pacman helper.
net-helper := 'wmde-net-helper'
net-helper-dst := usrdir / 'lib' / 'wmde' / net-helper
policy-network-dst := polkit-actions-dst / appid + '.Network.policy'
# WMDE: the root helper for printers, run by pkexec like the other two.
print-helper := 'wmde-print-helper'
print-helper-dst := usrdir / 'lib' / 'wmde' / print-helper
policy-printers-dst := polkit-actions-dst / appid + '.Printers.policy'

import 'cargo.just'

# Build recipes
[private]
default: build-release

# Install everything
install:
    install -Dm0644 {{'resources' / appid + '.metainfo.xml'}} {{metainfo-dst}}
    install -Dm0644 {{'resources' / 'polkit-1' / 'rules.d' / 'wmde-settings.rules'}} {{polkit-rules-dst}}
    install -Dm0644 {{'resources' / 'polkit-1' / 'actions' / appid + '.Users.policy'}} {{policy-users-dst}}
    install -Dm0644 {{'resources' / 'polkit-1' / 'actions' / appid + '.Packages.policy'}} {{policy-packages-dst}}
    install -Dm0644 {{'resources' / 'polkit-1' / 'actions' / appid + '.Network.policy'}} {{policy-network-dst}}
    install -Dm0644 {{'resources' / 'polkit-1' / 'actions' / appid + '.Printers.policy'}} {{policy-printers-dst}}
    install -Dm0755 {{cargo-target-dir / 'release' / name}} {{bin-dst}}
    install -Dm0755 {{cargo-target-dir / 'release' / helper}} {{helper-dst}}
    install -Dm0755 {{cargo-target-dir / 'release' / net-helper}} {{net-helper-dst}}
    install -Dm0755 {{cargo-target-dir / 'release' / print-helper}} {{print-helper-dst}}
    cd target/xdgen && find * -type f -exec install -Dm0644 '{}' '{{appdir}}/{}' \;
    cd resources/default_schema && find * -type f -exec install -Dm0644 '{}' '{{default-schema-target}}/{}' \;
    cd resources/icons && find * -type f -exec install -Dm0644 '{}' '{{iconsdir}}/{}' \;

# Uninstalls everything (requires same arguments as given to install)
uninstall:
    rm {{bin-dst}} {{metainfo-dst}} {{polkit-rules-dst}} {{policy-users-dst}}
    rm {{helper-dst}} {{policy-packages-dst}}
    rm {{net-helper-dst}} {{policy-network-dst}}
    rm {{print-helper-dst}} {{policy-printers-dst}}
    cd target/xdgen && find * -type f -exec rm '{{appdir}}/{}' \;
    cd resources/default_schema && find * -type f -exec rm '{{default-schema-target}}/{}' \;
    cd resources/icons && find * -type f -exec rm '{{iconsdir}}/{}' \;

# WMDE: the helpers are crates of their own outside default-members, so build-release skips them.
build-helper *args:
    cargo build --release -p wmde-optional-components --bin {{helper}} {{args}}
    cargo build --release -p wmde-bridge-acl --bin {{net-helper}} {{args}}
    cargo build --release -p wmde-printing --bin {{print-helper}} {{args}}

heaptrack *args:
    #!/usr/bin/env bash
    set -ex
    rm -fv heaptrack.wmde-settings.*
    cargo heaptrack --profile release-with-debug --bin wmde-settings -- {{args}}
    zstd -dc < heaptrack.wmde-settings.*.raw.zst + /usr/lib/heaptrack/libexec/heaptrack_env | zstd -c > heaptrack_env.wmde-settings.zst
    heaptrack_gui heaptrack.wmde-settings.zst

check-features:
    #!/usr/bin/env bash
    set -ex
    cargo check
    for service_manager in \
        "systemd" \
        "openrc"
    do
        cargo check --no-default-features --features "${service_manager}"
        for feature in \
            "page-accessibility" \
            "page-about" \
            "page-backup" \
            "page-bluetooth" \
            "page-date" \
            "page-default-apps" \
            "page-display" \
            "page-input" \
            "page-legacy-applications" \
            "page-networking" \
            "page-power" \
            "page-printers" \
            "page-region" \
            "page-sound" \
            "page-users" \
            "page-window-management" \
            "page-workspaces"
        do
            cargo check --no-default-features --features "${feature},${service_manager}"
        done
    done

# Bump cargo version, create git commit, and create tag.
# WMDE note: package versions come from git describe in the PKGBUILD, so this is only
# for the crate version; the debian changelog step was dropped with the debian/ tree.
tag version:
    find -type f -name Cargo.toml -exec sed -i '0,/^version/s/^version.*/version = "{{version}}"/' '{}' \; -exec git add '{}' \;
    cargo check
    cargo clean
    git add Cargo.lock
    git commit -m 'release: {{version}}'
    git tag -a {{version}} -m ''
