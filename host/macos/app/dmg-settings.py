# dmgbuild layout for "Aether Host": the app on the left, Applications on the right, the
# background from dmg-background.swift. Paths come in with -D app=… -D background=… -D icon=….
import os
app = defines["app"]
files = [app]
symlinks = {"Applications": "/Applications"}
badge_icon = None
icon = defines["icon"]
background = defines["background"]
format = "UDZO"
filesystem = "HFS+"
show_status_bar = False
show_tab_view = False
show_toolbar = False
show_pathbar = False
show_sidebar = False
window_rect = ((200, 120), (660, 400))
default_view = "icon-view"
icon_size = 112
text_size = 13
icon_locations = {os.path.basename(app): (170, 200), "Applications": (490, 200)}
