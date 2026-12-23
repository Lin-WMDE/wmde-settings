# Maintainer: WMDE <https://wmde.fun>
# Contributor: System76 <info@system76.com> (original cosmic-settings)
#
# Builds our fork Lin-WMDE/wmde-settings (branch wmde). WMDE settings app:
# installs /usr/bin/wmde-settings, /usr/lib/wmde/wmde-pkg-helper, /usr/lib/wmde/wmde-net-helper,
# /usr/lib/wmde/wmde-print-helper, the fun.wmde.Settings desktop/metainfo/polkit
# surfaces, per-page .desktop entries, appid icons, wmde-illustration-* status
# icons, and the fun.wmde.* default-schema tree under /usr/share/wmde/. It ships
# alongside cosmic-settings with no shared paths, so nothing here relates to cosmic-*.
#
# It absorbed wmde-sysinfo (the standalone System Information app): its collection layer
# is now the wmde-hardware crate and its content is the Hardware sub-page under System &
# accounts. Hence replaces/conflicts below.
pkgname=wmde-settings
pkgver=1.0.12
pkgrel=5
pkgdesc="WMDE settings application (fork of cosmic-settings) - fun.wmde.Settings"
arch=('x86_64')
url="https://wmde.fun"
license=('GPL-3.0-only')
# replaces is what makes `pacman -Syu` actually REMOVE an installed wmde-sysinfo; dropping
# the package from the repo alone would leave it on the machine forever as a foreign one.
# conflicts covers the paths that bypass -Syu (pacman -U, a fresh pacman -S).
# provides is deliberately absent: this package installs no /usr/bin/wmde-sysinfo, so
# claiming the name would be a lie and would keep `pacman -S wmde-sysinfo` alive for good.
replaces=('wmde-sysinfo')
conflicts=('wmde-sysinfo')
# Runtime: wayland client, xkbcommon, udev (display page), pipewire (sound page audio
# client), fontconfig/expat (font handling). Verify with namcap. libpulse is not here: the
# binary neither links nor dlopens it and runs no pactl.
# hwdata came in with the Hardware page: without /usr/share/hwdata/{pci,usb,pnp}.ids the
# PCI, USB and display rows can only show raw hex ids. pciutils is deliberately NOT here -
# the point of absorbing wmde-sysinfo was to drop the two `lspci -nn` subprocesses.
# hicolor-icon-theme: the package installs into /usr/share/icons/hicolor and namcap
# errors without it. It arrives transitively through wmde-icons, but a standalone
# `pacman -S wmde-settings` should be correct on its own.
# Optional components (Applications > Optional components): checkupdates comes from
# pacman-contrib and needs fakeroot (an optional dependency there, required here); pkexec
# from polkit starts /usr/lib/wmde/wmde-pkg-helper, which runs pacman in a transient unit
# (systemd-run) under systemd-inhibit. "Update" opens wmde-term with sudo pacman -Syu.
# Bridges (Network > Bridges and VLAN): pkexec starts /usr/lib/wmde/wmde-net-helper, which
# adds or removes one "allow NAME" line in QEMU's /etc/qemu/bridge.conf; qemu itself stays
# optional, the toggle shows only where qemu-bridge-helper is installed.
# Printers (Devices > Printers): IPP to cupsd's local socket for reading, pkexec starts
# /usr/lib/wmde/wmde-print-helper for lpadmin and friends. CUPS stays optional: it comes with
# the printing optional component, and without it the page points there.
# noto-fonts: the toolkit embeds no fonts, the interface is drawn with Noto Sans.
depends=('glibc' 'gcc-libs' 'noto-fonts' 'wayland' 'libxkbcommon' 'libinput' 'udev'
         'pipewire' 'fontconfig' 'expat' 'dav1d' 'hwdata'
         'hicolor-icon-theme' 'pacman-contrib' 'fakeroot' 'polkit' 'systemd' 'sudo')
# Sibling WMDE forks consumed as local path/patch crates at build time; runtime
# integration (daemon, panel, comp) is provided by their own packages.
makedepends=('rust' 'cargo' 'just' 'git' 'clang' 'lld' 'pkgconf' 'dav1d'
             'wmde-comp' 'wmde-panel' 'wmde-settings-daemon' 'wmde-bg')
source=("$pkgname::git+https://github.com/Lin-WMDE/wmde-settings.git#branch=wmde")
sha256sums=('SKIP')

pkgver() {
  cd "$srcdir/$pkgname"
  # WMDE version: <COSMIC major.minor>.<WMDE release>.<commits since the nearest tag>.g<short>.
  local desc
  desc=$(git describe --long --tags --match 'pre-*' --abbrev=7 2>/dev/null || true)
  if [ -n "$desc" ]; then
    printf '1.12.4.%s.g%s' "$(printf '%s' "$desc" | sed -E 's/.*-([0-9]+)-g[0-9a-f]+$/\1/')" "$(git rev-parse --short=7 HEAD)"
  else
    printf '1.12.4.%s.g%s' "$(git rev-list --count HEAD)" "$(git rev-parse --short=7 HEAD)"
  fi
}

build() {
  cd "$srcdir/$pkgname"
  # x86-64-v3 (AVX2/BMI2) baseline for the WMDE repo; runs on Haswell+ (and the VM).
  export RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }-C target-cpu=x86-64-v3"
  just build-release
  just build-helper
}

package() {
  cd "$srcdir/$pkgname"
  # installs /usr/bin/wmde-settings, fun.wmde.Settings[.<Page>].desktop entries,
  # the metainfo/polkit surfaces, appid + wmde-illustration icons, and the
  # fun.wmde.* default schemas under /usr/share/wmde/ (root matches libcosmic).
  just rootdir="$pkgdir" prefix=/usr install
  install -Dm644 LICENSE.md "$pkgdir/usr/share/licenses/$pkgname/LICENSE.md"
}
