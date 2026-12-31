# What's new in Latent

The first number changes when something big does, the second with every round of new features, and the
third for fixes only.

## 1.4.0 (2026-12-31)

### New

- **Latent is free software.** Everybody may use it, pass it on and change it, under the GNU General Public License,
  version 3. "About" in the Help menu shows the license and where the source is. It comes without any warranty.
- **Nikon raws with High Efficiency compression (HE and HE\*) open as raws**, with all settings. Before, only the
  camera's picture was shown. They open faster than Nikon's lossless raws. Checked with photos from a Zf and a Z8; the
  Z9 and Z6 III write the same kind.
- **Raws from Sigma cameras with Foveon sensors (X3F) open**, with white balance and everything else. Tried with photos
  from the SD9, SD10, SD14, SD15, DP1, DP1s and DP2 Merrill; the other DP cameras, the SD1 and the other Merrills are
  built the same way.
- **A new icon**: four discs with a corner missing. Between them you see a frame that nobody drew, like the picture
  that is on a film before it is developed.
- **More to do with whole masks.** Right-click a mask in the list, or click the three dots beside it, to invert it
  (Ctrl+I), duplicate it (Ctrl+J), or give it a name. "Duplicate inverted" makes a mask of everything else, for settings
  of its own. Add another mask of the photo, subtract it, or keep only what is in both; the other mask stays as it is.
  Copy a mask and paste it, also inverted, into the same or another photo: it is added to the masks that are there.
- **Remove is better at large things.** Edges like a ridge or a roof go on straight behind what you remove, and things
  that look like nothing beside it, such as a chimney, are no longer copied into its place. Large areas can still need
  a few strokes or "Try again". Spots you made before stay exactly as they are; delete one and paint it again to use
  the new way.

### Good to know

- Photos with a named mask, or with one that has another mask as a part, can't be opened with their edits in Latent 1.3
  or older. The same goes for photos in which something is removed with 1.4.
- Sigma's Quattro cameras store their photos differently and aren't supported yet. Latent shows the camera's picture
  for them.
- Sigma raws taken in low light have more color noise than in Sigma's own program. Photos from the SD9 and SD10 come out
  a little brighter than the camera's picture.

## 1.3.0 (2026-12-31)

A round for quality: how photos look, how fast Latent feels, and many small things in daily use. It comes from a
review of the whole program.

### New

- **Highlights and Shadows keep local contrast.** They now look at how bright the surroundings of each place are, so
  bright skies get darker and dark corners brighter while bark, fur, fabric and clouds keep their depth. Before, strong
  settings made a photo flat and hazy. Photos you edited before keep their look; "Keep local contrast" under Light
  switches them over.
- **Raws at high ISO open clean.** Latent measures the noise of each photo. Noisy ones start with stronger color noise
  reduction, a little brightness noise reduction and less sharpening, so the colored speckles are gone before you
  touch anything. Photos at low ISO open exactly as before, and so do photos you already edited; "Adapt to the noise"
  under Detail switches those over.
- **Tab hides the panels** and the filmstrip, and shows them again. The stars stay.
- **Zoom and the open tool stay** when you go to the next photo, so you can check focus or remove dust in a whole
  series without starting again each time.
- **Rate and go on**: Shift with 0 to 5, Z, X or U marks the photo and shows the next one.
- **Right-click a thumbnail** for copy, paste, a new version, export, albums and keywords, Show in Explorer and the
  Recycle Bin.
- **Sliders in small steps**: hold Shift while dragging, or press Up and Down with the mouse over a slider.
- **See a photo without one section**: sections you changed have an eye to hold down, and a reset.
- Select more photos with Shift and the arrow keys. Ctrl+Shift+A selects only the open one.
- Ctrl+= and Ctrl+- zoom the photo in steps, and Ctrl+0 fits it.
- In a tool with a brush, hold Space and drag to move the photo.
- While cropping, X turns the frame, Ctrl+[ and Ctrl+] turn the photo, dragging beside the frame turns it by hand, and
  Shift keeps the shape of the frame.
- A "Tools" menu, and a list of keyboard shortcuts (F1) that has all of them.
- Latent remembers its window, the filter, the size of the grid, which sections are open and the folder of your last
  export.
- Dropping several photos on the window selects all of them.
- Downloads of AI models can be stopped, and end by themselves when the line is dead.

### Faster

- The first picture of a photo is there in 2 to 20 ms for Canon, Nikon, Leica and Fujifilm raws, where it took 150 to
  260 ms.
- While nothing changes, the photo isn't drawn again: moving the mouse over the panels costs the graphics card about
  a tenth of what it did. Good for laptops on battery.
- Drawing a frame takes about 30% less time, and nothing is worked out for the empty area around the photo.
- Temperature and Tint respond 3 to 15 ms faster per step.
- Long brush strokes stay smooth: a dab late in a stroke takes 1 ms instead of 5.5.
- Exports at a smaller size take about a third less time, and 16-bit TIFFs about 40% less.
- Large libraries and folders: less work per frame while many photos are selected or changed at once.

(Times on a PC with an RTX 3080.)

### Fixed

- Pressing Tab could switch off all keyboard shortcuts until the next click.
- Typing a number into a slider made an undo step for every key, and a double-click to reset made two.
- Ctrl+Plus and Ctrl+Minus changed the size of the whole interface.
- Picking the white balance or a color could go through a menu that was open over the photo.
- On keyboards where [ and ] need AltGr, changing the brush size turned the photo.
- F, Space and B worked on the photo behind an open dialog.
- Ctrl+V did nothing while the clipboard held a picture or files.
- With lens correction, the corners of a photo at full size were a little softer than the middle, or the other way
  round, with a visible border between them. Photos with such lenses are now equally sharp everywhere, which can make
  an export differ slightly from an earlier one.
- A problem of the graphics card, like full video memory while adding a mask, could close Latent. It now says what
  happened.
- Two downloads of the same AI model at once could leave a broken file that was never fetched again.
- If the list of the library's folders couldn't be read once, the next change could empty it.
- After a power failure right after a save, a photo's edits could be lost. Saves now wait for the disk.
- A full disk during a change to thousands of photos made the window stop for seconds, again and again.
- An AI model that finished downloading switched noise reduction on for the photo that was open by then, not the one
  you asked for.
- A version of a photo that was deleted while something still worked on it could come back.
- Latent never writes onto a camera's card anymore. Photos opened straight from a card can be edited and rated, but
  keep nothing; Latent says so once and offers to copy them first. A card is the folder `DCIM` at the top of any
  drive, and everything on a drive that can be taken out and has that folder.
- One folder on a card that can't be read no longer keeps the others from being copied.
- A photo whose path is too long for the Recycle Bin now gets a message that says so.
- Unfinished files that were left when Latent was ended during a copy are cleaned up.

## 1.2.1 (2026-12-30)

### Fixed

- Latent could stop when its window changed its size at the same moment as it opened, exported or denoised a photo.
  Your edits were safe. On Windows it could even happen right after the start.

## 1.2.0 (2026-12-30)

### New

- **Film looks.** Press P and choose "Film": 16 films, each with a small picture of your photo. Portra 160, 400 and 800,
  Ektar, Gold, UltraMax, Fujifilm C200, Superia X-Tra 400 and Pro 400H; the slide films Kodachrome 64, Ektachrome E100,
  Provia and Velvia; and Vision3 50D, 250D and 500T from the cinema.
- They aren't filters over the finished picture. Latent works out what the light would do to the layers of the film,
  and for negatives and cinema films also to the paper or film they are printed on, from measured data.
- **Grain, glow and softness of the real films.** Each film has the grain that its maker measured, separately in its
  red, green and blue layer, and as large as on a 35 mm negative. Bright lights get the red glow that the back of a
  film throws back, and fine detail is as soft as on film. Each has its own slider: 100 is what the film really does.
- **Film exposure** gives a negative more or less light than its maker says, while the picture stays as bright. More
  opens the shadows and makes them cleaner, less makes them darker and grainier.
- "Amount" makes a film weaker or stronger. All other settings work as before, and presets can contain a film.
- Films work on raws, JPEGs and PNGs. Older versions of Latent leave photos with a film alone.

## 1.1.0 (2026-12-30)

### New

- "Merge to a panorama" in the Photo menu puts 2 to 20 raws that overlap next to each other in one large raw. They can
  be in one row, in several, or all around, and held by hand. They need the same camera, the same zoom, and a third or
  so in common.
- You choose how the panorama gets flat, or leave it to Latent: like one photo with a wide lens, as a cylinder, or as a
  sphere.
- Where the photos meet, they are made equally bright, and people who walked by are shown whole or not at all. The
  horizon is made level, and the empty corners are cropped. You can change that crop like any other.
- The new photo is a DNG file next to the others, like DSC01234-Panorama.dng, with at most 50 megapixels.
- "Include location" in the export dialog. Without it, nobody learns from the file where the photo was taken.
- "Edits from Lightroom" also takes over keywords, for photos that have none in Latent yet. They come from `.xmp` files
  and from the photos themselves, not from the catalog of the cloud version.

## 1.0.0 (2026-12-30)

The first version that does all of the main work, from the camera's card to the finished photo.

### New

- "Move to Trash" in the Photo menu (Delete key) takes photos away, with their edits and versions. On Windows they go
  to the Recycle Bin. Latent asks first and deletes nothing itself, so you can put everything back from there.
- "Move all rejected to Trash" does that for every photo you marked with X. A photo stays if one of its versions isn't
  rejected.
- "Show in Finder" (or Explorer) in the File menu.

### Faster

- Exporting a JPEG takes about a third less time, and half as long with a limit for the file size. The pixels are the
  same as before.
- Exporting the open photo after AI noise reduction takes half a second instead of 7 to 11 seconds. Before, the AI did
  all of its work again.
- Thumbnails of raws from newer Canons (CR3), Fujifilm and Sony read only the small picture in the file, not all of it.
  You notice that the most with a slow drive or card.

(Times on a MacBook Air M2.)

## 0.9.0 (2026-12-30)

### New

- "Merge to HDR" in the Photo menu makes one raw out of 2 to 9 raws of the same thing with different exposures. It
  has the bright parts of the dark photos and the clean shadows of the bright ones, and you edit it like any other
  raw. It starts with automatic light. Nothing happens to the photos it is made from.
- Photos from the hand are lined up, also if they are turned or tilted a little. What moved in between is taken from
  one photo only.
- The new photo is a DNG file next to the others, like DSC01234-HDR.dng, about 130 MB for 33 megapixels. Other
  programs can read it, too.

## 0.8.0 (2026-12-30)

About how raws look before you do anything.

### New

- Every raw starts a little sharper and without the colored spots that noise makes. That leaves noise itself
  about as it was, instead of sharpening it too. "Basic sharpening" and "Basic color noise reduction" in Detail
  turn it off, and the sliders add to it. JPEGs stay as the camera made them.

### Changed

- Photos that you edited before keep their look. Photos without edits, and photos you only rated, get the new one.
- Settings from Lightroom that have a number for sharpening or color noise get only that number.
- Exporting a raw takes a bit longer, about 0.05 seconds each on a MacBook Air M2.

### Fixed

- The Color noise slider drew magenta lines around a blown out sky, and took some of the color of small things.
  Photos that use it look slightly different now, mostly there.

## 0.7.1 (2026-12-30)

For Macs.

- The window shows more colors than sRGB on a Mac too, if its screen has them. "Show more colors than sRGB" in
  the View menu turns that off.
- Exporting many photos on a Mac takes about a third less memory, at the same speed.
- The small pictures of presets and the dots of point color have the same colors as the photo, on all systems.

## 0.7.0 (2026-12-29)

About how the photo itself looks: skies, colors and white balance.

### New

- Highlights are recovered. Where the sensor clipped only one or two of its three colors, Latent works out the
  rest from the others, so skies, clouds and snow come back when you pull Highlights down. "Recover highlights"
  in Light turns it off.
- White balance in kelvin, with a list: As shot, Daylight, Cloudy, Shade, Tungsten, Fluorescent and Flash. A
  warmer or cooler light doesn't make the photo brighter anymore. For raws; JPEGs keep the sliders from -100 to 100.
- More colors than sRGB. Monitors that can show them get them, and so do exports in Display P3, Adobe RGB and
  the new ProPhoto RGB. On a Mac the exports have them, the window not yet.
- Choose a preset when you copy from a card, and every photo starts with it. The history can take it back.
- Order photos by date, name or stars in ordinary folders too. The button is next to the number of photos. A
  photo that gets a star stays where it is until you sort again.

### Changed

- Photos that you edited before keep their look, with highlights as they were. Tick "Recover highlights" to
  change that. Photos without edits look different where they are blown out.

## 0.6.1 (2026-12-29)

Fixes from a review of the last two versions:

- Another preset takes the place of the one before in all selected photos, not only in the open one.
- Changing many photos at once goes on in the background, so the window doesn't stand still.
- Undo reaches all photos that were changed together, however many others were looked at since then.
- The history survives stars, a second window, and going back to the start.
- Two windows of Latent no longer forget each other's export presets, and never overwrite each other's exports.
- A version is only deleted if it is still the one you were asked about.
- If copying from a card was interrupted while it wrote the edits of a photo, the next copy completes them.
- A photo from a card never gets the versions of an older photo with the same name.
- Exports can't get names that Windows doesn't allow, like "CON".
- A damaged CRW file can't keep Latent busy forever.
- Photos with the new mask settings are marked, so that older versions of Latent leave them alone.

## 0.6.0 (2026-12-29)

The main tools for editing, made complete.

### New

- Save your own presets (Ctrl+Shift+N, or "Save as preset" in the list of presets): choose a name, a group and
  what the preset changes. Right-click one to update, rename or delete it. A preset is one small file that can
  be given to others, who add it with "Add…".
- Edit several photos at once: select them, and what you change on the open one changes in all of them. Only
  the settings you touch are taken over. The switch for it is above the sliders. Crop, healing and masks stay
  with their photo.
- History, at the end of the side panel: everything that was done to a photo. Point at a step to see how the
  photo looked then, and click to go there. It is kept with the photo, so undo also works after a restart.
- Versions (Ctrl+D): edit the same photo in several ways, for example once in color and once in black and white.
  Each version has its own edits, stars, albums and export. The photo isn't copied, only a small file is added.
- Masks have curves (for brightness, red, green and blue), hue, noise and color noise. Below zero, the two for
  noise keep more of it than the rest of the photo. They are also taken over from Lightroom's masks, except
  color noise, which Lightroom's masks don't have.
- Export presets: keep the options of an export under a name and choose them again. Three are there already.
- Names for exported files, made of your own words, the photo's name, a number, the date and the camera.
- Exports in Display P3 or Adobe RGB, for print shops and programs that ask for them. The photo looks the same
  as in sRGB, so there are no additional colors.

### Changed

- Undo takes a change back in all photos that got it in the same step, also after pasting.
- Renaming or deleting a large album doesn't hold up the window anymore.
- Exporting takes about 100 MB less memory.

### Fixed

- Upright photos from Canon's CRW and Phase One's IIQ files opened on their side. CRW files also have their
  date now.
- An exported JPEG or PNG could say that it is in Adobe RGB, if the picture it was made of said so.

## 0.5.1 (2026-12-29)

Copying from a camera card is safer. Please don't empty a card that was copied with 0.5.0 before you have
looked at the copies.

### Fixed

- A photo on the card could be left out if the library had another one with the same name, size and second,
  as two cameras can make them. Now the files themselves are compared, and photos that can't be compared,
  because their drive isn't connected, are copied.
- A copy could get old edits that were left in the folder by a photo with the same name.
- If copying was stopped at the wrong moment, a photo could stay without its edits. Copying again adds them.

## 0.5.0 (2026-12-29)

Your whole photo library, without a cloud: from the camera card to the photo you look for years later.

### New: the library

- All photos of the folders you add, in one place (L). They stay where they are, and nothing is uploaded.
- Search (Ctrl+F) finds names, folders, dates, cameras, lenses, albums and keywords, and shows results while
  you type. Dates, folders and keywords can also be clicked on the left.
- Albums and keywords (Ctrl+K). They are kept next to each photo, like the edits, so they move along with it.
- Photos on a drive that isn't connected are still shown, with their stars and small pictures.
- "Copy from a camera card" puts photos and videos into a folder for each day. Every copy is compared with
  the card, nothing is ever replaced, and the card stays as it was. It leaves out what the library has already,
  and makes a second copy on another drive if you like.

### New: find it in other photos

Mask something once, and Latent finds it in the rest of the shoot.

- "Find it in other photos…" on the mask screen looks for what a mask selects in the selected photos, or in all
  that are shown. Each gets a mask of its own with the same settings, and if you like the settings for the
  whole photo as well.
- Latent says where it isn't sure. "Check" goes through these photos: say "It’s right", or correct the mask.
- It learns from your corrections: "Try them again" looks at the unsure photos once more.
- One Undo takes all of it back.
- "Only masks to check" in the filter shows the photos that are still open.

The AI for this runs on your computer. It is the one for objects, a download of 20 MB the first time.

## 0.4.2 (2026-12-29)

### Better

- Easier on computers with 8 GB of memory: exports work on two photos at once instead of three, and
  "AI, best quality" asks before it uses about 3 GB.

## 0.4.1 (2026-12-29)

### Better

- The file size limit for exports understands MB: type 15MB, 1.5 MB or 800 KB. A small number without a
  unit means MB.

### Fixed

- Enter after typing the file size no longer starts the export as well.

## 0.4.0 (2026-12-29)

### New
- Latent for Mac, with Apple's or Intel's processors. Shortcuts use Cmd there, two fingers move the
  photo and pinching zooms, and photos can be opened from the Finder.

## 0.3.0 (2026-12-29)

Made for getting through a whole shoot.

### New

- All photos of a folder in a grid: press G, or the button next to the filter. Arrow keys, stars, flags and
  selections work there, too. Double-click a photo to see it large.
- Compare photos side by side: press N. The left one stays while the arrow keys go through the others, and
  both show the same part. K keeps the one on the right and goes on.
- Choose what to paste: Ctrl+Shift+V asks which kinds of settings the selected photos get, like only the
  colors. Everything else in them stays as it is. Ctrl+V pastes the same kinds again. Crop, healing and masks
  can be pasted, too.
- An export can be stopped with the cross next to its progress. Photos that are finished stay.

### Better

- Browsing big folders is faster and needs less memory: only the last 400 thumbnails are kept.
- Photos that another program puts into the open folder show up by themselves while browsing.
- Exporting many photos takes about half as long. It shows how many are done and how much time is left.
- If photos can't be exported, a list says which ones and why.

### Fixed

- After a crash, Latent said so at every start instead of once.
- A and Shift+A could change the photo while F11 hides the tools.
- Starting took long if a folder from before is on a network drive that is off, and such folders were
  forgotten.

## 0.2.0 (2026-12-29)

A new look, and the first version made for others to try.

### New

- Menus for everything, with their shortcuts next to them. F1 lists all shortcuts.
- The tools are always at the same place: Edit, Crop, Heal, Masks and Presets.
- Sliders show what they do: from cold to warm, or from one color to the next. What you changed is amber.
- Every section of the panel can be closed and reset on its own.
- A start page with the folders you had open last.
- Export has its own dialog.
- F11 shows only the photo.
- Parts of a mask are added, subtracted or intersected with one set of buttons.
- An icon of its own.
- Turn a photo without opening the crop tool: Ctrl+[ and Ctrl+].
- "About" collects what is needed to report a problem.
- Snapshots: keep versions of your edits and go back to them.
- Point color: pick a color in the photo and change only what looks like it.
- Purple and green edges next to bright things can be removed.
- Photos are shown in the right colors on monitors with more colors than usual.
- The export settings are remembered.

### Fixed

- A rare crash when many things happened at once.
- Latent starts on computers without the Visual C++ runtime.
- Opening a folder without photos says so.

## 0.1.0 (2026-12-28)

The first version.

- Opens raw files of nearly every camera, with JPEG and PNG.
- Light, color, curves, color grading, effects, noise reduction with and without AI.
- Crop, straighten, perspective, healing, and masks with and without AI.
- Presets, profiles and LUTs, also those from Lightroom, and its edits.
- Corrects lenses by itself.
- Exports JPEG, PNG and TIFF.
