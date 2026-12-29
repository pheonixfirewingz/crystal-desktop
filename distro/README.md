# Crystal Linux

An immutable, image-based Arch Linux that ships the Crystal desktop. It is
built with [mkosi](https://github.com/systemd/mkosi) on the systemd
"image-based OS" design that [ParticleOS](https://github.com/systemd/particleos)
also uses, with a much smaller package set.

## Design

| Part | How |
|---|---|
| `/usr` | erofs, read-only, sealed by dm-verity. The verity root hash is signed with the image key, and the kernel accepts only a signed `/usr` (`systemd.image_policy=usr=signed`). Nothing can change the OS at run time, root included. |
| Boot | systemd-boot and a signed unified kernel image (UKI: kernel, initrd, command line, microcode, verity root hash, TPM2 PCR policy). `lockdown=integrity`. |
| Writable state | One root partition holding `/etc`, `/var` and `/home`, made by systemd-repart on first boot in the free space. LUKS2, sealed to the TPM under the UKI's signed PCR 11 policy, with no other keyslot until `run0 crystal-secure-setup` adds a recovery key and an optional boot PIN. PCR 11 alone does not stop another OS on the same machine: its root can replay a signed UKI's measurements into PCR 11 and unlock the disk. On a dual-boot machine, set the boot PIN, so the TPM alone is not enough. Without a recovery key, losing the signing key or clearing the TPM loses the data. |
| `/etc` | Starts empty. Image configuration is linked from `/usr/share/factory/etc` (`mkosi.extra/usr/lib/tmpfiles.d/etc.conf`), so it follows `/usr` on every update. PAM lives in `/usr/lib/pam.d`. |
| Updates | `crystal-update` rebuilds this image on the machine from Arch Linux's own mirror (`geo.mirror.pkgbuild.com`). It signs the result with the machine's image key, which is sealed to the TPM, and systemd-sysupdate writes it to the inactive A/B slot. Boot counting (3 tries) falls back to the previous version if the new one does not boot. It runs weekly (`crystal-update.timer`), from Refract › Updates, or as `run0 crystal-update [--reboot]`. The new version starts at the next boot. Refract lists the image's packages (`/usr/lib/crystal-linux/packages`) and the updates waiting in Arch's repositories. |
| Apps | Flatpak with Flathub preconfigured. The first boot with a network installs the apps in `/usr/share/crystal-linux/default-apps` (Bazaar, the app store), each once: one the user removes stays removed. `pacman` is in the image only to build the next image; the running `/usr` cannot change. There is no `sudo`: use `run0`, or Polkit from Refract. |
| Network | NetworkManager with systemd-resolved, a stable MAC address per network, and IPv6 privacy addresses. nftables drops every incoming connection except replies (and DHCP/DNS for the hotspot). |
| Kernel | Arch `linux` with hardening sysctls (`60-crystal-linux-hardening.conf`), rare protocols, rare filesystems and FireWire disabled, and zram for swap. |

Package set: `mkosi.conf`, which is `plan/linux_distro.md` without its
optional rows. The optional features are profiles:

| Profile | Adds |
|---|---|
| `cjk` | Noto CJK fonts (about 300 MB) |
| `input-method` | Fcitx5 with Chinese, Japanese and Korean engines |
| `printing` | CUPS, cups-pk-helper, SANE, Avahi |
| `security-keys` | fprintd, pam-u2f, PC/SC smart cards |
| `network-shares` | GVfs with SMB, Avahi |
| `calendar` | evolution-data-server |
| `nvidia` | NVIDIA GSP firmware and NVK (`vulkan-nouveau`) |

## Build

You need mkosi 26 or newer (`pacman -S mkosi`, or a checkout of
`github.com/systemd/mkosi` run as `MKOSI=…/bin/mkosi`). The build runs
unprivileged through user namespaces (`/etc/subuid`). The first run downloads
a tools tree.

```sh
mkosi -C distro genkey     # once: distro/mkosi.key + mkosi.crt (gitignored)
distro/build.sh            # Crystal release build + image
distro/build.sh --profile printing,cjk
```

**Back up `mkosi.key` and `mkosi.crt` offline.** They sign every UKI and
`/usr`. If you lose them, you cannot build updates that installed machines
accept, and those machines' disks open only with their recovery key.

Output in `distro/mkosi.output/`:

- `CrystalLinux_<version>.raw`: the whole disk image (ESP + `/usr` slot A)
- `CrystalLinux_<version>.efi`: the signed UKI
- `CrystalLinux_<version>.usr-x86-64*.raw`: the split partitions, for updates

### Updates

Crystal Linux updates itself (above). It needs the image key, so installs
seal `mkosi.key` to the TPM as the credential
`crystal-linux.signing-key` (`install-dualboot --signing-key distro`
writes it to the ESP's `loader/credentials/`). On a whole-disk install, put
it in `/etc/credstore.encrypted/`:

```sh
systemd-creds encrypt --with-key=tpm2 --tpm2-pcrs= --name=crystal-linux.signing-key \
    mkosi.key /etc/credstore.encrypted/crystal-linux.signing-key
```

Arch packages come from Arch's servers at every rebuild. Crystal itself is
carried over from the running system. To give it a newer Crystal from this
repository, run `distro/tools/push-crystal` as root on the other OS of a
dual boot. It builds Crystal and leaves a tree signed with the image key in
the ESP, and the next `crystal-update` uses it.

## Try it in a VM

```sh
mkosi -C distro --extra-tree mkosi.output/crystal-tree --image-version VERSION \
    --qemu-args="-device VGA" vm
```

This uses QEMU, OVMF and swtpm from the tools tree. Pass the same
`--extra-tree` and `--image-version` that the build used. The VM runs on a
copy of the image (`Ephemeral=yes`), and every run gets a new software TPM.
The first boot of each run makes and seals a new root, so reboot inside the
VM to test TPM unlocking. `-device VGA` gives the login screen a display;
without one it keeps restarting.

## Install

### Whole disk, or a USB stick

Write the image to the disk with `dd` or `mkosi burn /dev/sdX`. On first boot
it adds `/usr` slot B and the encrypted root in the rest of the disk.

### Dual boot next to an existing Linux

From the other OS, as root:

1. Make 30 GB or more of unallocated space. If the disk is the usual
   Arch-family btrfs-on-LUKS2 layout (Garuda, EndeavourOS):

   ```sh
   distro/tools/shrink-btrfs-luks /dev/nvme0n1p2 80G           # shows the plan
   distro/tools/shrink-btrfs-luks /dev/nvme0n1p2 80G --apply   # does it
   ```

2. Install:

   ```sh
   distro/tools/install-dualboot distro/mkosi.output/CrystalLinux_<version>.raw /dev/nvme0n1
   ```

   This adds three `/usr` partitions to the free space and never touches
   existing ones. It copies systemd-boot and the UKI into the existing ESP,
   adds menu entries for the other boot loaders it finds there (for example
   `EFI/Garuda/grubx64.efi`), and makes "Crystal Linux" the first UEFI boot
   entry (`--keep-boot-order` keeps the current one first instead). Add
   `--signing-key distro` so the installed system can update itself.
3. Reboot. The first boot makes and encrypts the root partition. Then the
   login screen's first-run setup asks for language, keyboard and time zone,
   and creates your account.
4. Open Onyx and run `run0 crystal-secure-setup` to save a recovery key
   (`--pin` also asks for a PIN at every boot).

If Crystal Linux cannot update itself, install a newer image into its other
`/usr` slot from the other OS:

```sh
distro/tools/update-dualboot distro/mkosi.output/CrystalLinux_<version>.raw /dev/nvme0n1
```

It writes the empty (or older) slot only, keeps the image's partition
UUIDs and flags, and adds the UKI with three boot tries, so systemd-boot
falls back to the running version if the new one fails.

The boot menu shows one Crystal Linux entry. After an update the new
version is added next to the running one; once it has booted successfully,
`crystal-linux-prune-boot.service` removes the other (or, if the new one
failed three times, the failed one).

Remove it again with `distro/tools/uninstall-dualboot /dev/nvme0n1` from the
other OS. This deletes its partitions and data, and its ESP files and UEFI
entry.

### Secure Boot

The UKI and systemd-boot are signed with your key, and the ESP carries
`loader/keys/` for systemd-boot's manual enrollment (`secure-boot-enroll
manual` adds an "Enroll Secure Boot keys" menu entry when the firmware is in
setup mode). In a dual boot, enrolling only Crystal Linux's keys stops an
unsigned boot loader such as Garuda's GRUB from starting. Sign it with the
same key or leave Secure Boot off. With Secure Boot off, the disk stays
sealed to your signed UKIs (signed PCR 11). What you lose is the guarantee
that the boot chain was not swapped before the TPM is asked.
