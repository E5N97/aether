# App icon

`App/AppIcon.icon` is an Icon Composer document (open it in Xcode's Icon Composer to edit).
One glass layer, the azure phoenix (`Assets/Phoenix.png`, 1024 px, transparent), on a deep navy
gradient fill. The phoenix was lifted off its white background by colour-to-alpha against white,
keeping enclosed highlights opaque and trimming the soft outer glow. iOS renders the Liquid Glass and the Dark, Tinted and Clear looks itself.

`AppIcon-1024.png` is the Default rendition, flattened, for places outside iOS
(the Windows host's .ico). Re-export after changing the icon:

    ictool App/AppIcon.icon --export-image --output-file tools/icon/AppIcon-1024.png \
      --platform iOS --rendition Default --width 1024 --height 1024 --scale 1

(`ictool` is in Xcode.app/Contents/Applications/Icon Composer.app/Contents/Executables.)
