# Rollback bootloader

OTA rollback needs an ESP-IDF bootloader built with
`CONFIG_BOOTLOADER_APP_ROLLBACK_ENABLE`. espflash's bundled bootloader doesn't
have it. Build one with:

```sh
tools/build-ota-bootloader.sh
```

The script needs Docker and network access. It runs ESP-IDF 6.1.1 from
`espressif/idf@sha256:2b4f966c37eaedc19542b0637a5f850b2eff9478d8e858192aa0073d92c2dc91`
(ESP-IDF revision `051e4c4eb20346e043cdd47bc388fde75ff8af63`). The container
mounts only a fresh `target/ota-bootloader.*` directory, not the repository.
Set `IDF_IMAGE` to use a different image.

[`sdkconfig.defaults`](sdkconfig.defaults) selects ESP32-C6, rollback, DIO
80 MHz 4 MiB flash and a partition table at `0x8000`. The script checks that
rollback is enabled and that the bootloader fits below `0x8000`. The partition
table is read from flash at boot, so the ESP-IDF project's own default table
doesn't matter.

## Output

All of these are ignored by Git:

| File | Contents |
|---|---|
| `esp32c6-rollback.bin` | The bootloader. [`espflash.toml`](../espflash.toml) points to it. |
| `sdkconfig.generated` | Full resolved configuration |
| `container-image.txt`, `idf-revision.txt`, `idf-submodules.txt` | Provenance |
| `SHA256SUMS` | Digests of the binary and configuration |
| `build.log` | Full build output |

A build on 2026-12-10 produced a 21,712-byte bootloader (11,056 bytes free
below the partition table) with SHA-256
`250a6f219b502aed79e14c96da51925c5228a87a4b36cc7c143003b14a52715f`.
That records one build. Later builds aren't guaranteed to be byte-identical.
