# nikon-he

Decodes the sensor data of Nikon raws with High Efficiency compression (HE and HE*). It gets the bytes of the sensor
data and the size of the photo, and returns the values of the sensor. Finding them in the file, colors and everything
else is up to the caller. No unsafe code, and damaged data is an error.

## Where it comes from

Ported from `src/decoders/nikonhe.cpp` of [LibRaw](https://github.com/LibRaw/LibRaw), snapshot 202611, commit
`b2065d21f2fa40c732d7b2eccb04ddf097366659`.

- Copyright (C) 2024 Alexey Danilchenko
- Copyright (C) 2024-2026 Alex Tutubalin, LibRaw LLC

Like the original it can be used under the GNU LGPL 2.1 (`LICENSE.LGPL`) or the CDDL 1.0 (`LICENSE.CDDL`).

## What is different

- LibRaw goes over the whole photo three times and keeps 8 bytes for each pixel in between. Here each slice of 64 rows
  goes from bits to finished values on its own, and only 8 rows of it are in memory at a time. For its last rows it reads
  the first three precincts of the next slice as well.
- The table of 8192 numbers for predicting how many bits a group has is a formula (`predicted` in `src/slice.rs`).
- Only what these cameras use is there. The order of packets of the JPEG XS standard, files without intoPIX's additions,
  colors at half the width and other precisions are `Error::Unsupported`. LibRaw has code for some of that.
- LibRaw ignores errors in all but the last packet of a row. Here every one counts.

## Compare it with LibRaw

`examples/compare.rs` compares every value and shows the time. For the reference, build LibRaw and write for each file,
after `open_file` and `unpack`: `raw_width` and `raw_height` as 32 bit numbers, then the rows of `rawdata.raw_image`,
each `raw_width` values (rows are `raw_pitch` bytes apart in memory).

Every value was the same for these files on 31 December 2026:

| File | Size | From |
| --- | --- | --- |
| `Nikon_Zf_HE-star.NEF` | 6064 x 4040 | raw.pixls.us (CC0) |
| `Nikon-Z8-HE-Star.NEF` | 8280 x 5520 | github.com/tellodaniel/revelraw-sample-raw-files (CC0) |
| `Nikon-Z8-HE.NEF` | 8280 x 5520 | the same |

Files from a Z9 or Z6 III and smaller sizes (DX, 1:1, 16:9) are still to be compared.
