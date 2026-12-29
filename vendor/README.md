# Vendored crates

## gpui_platform_macos

gpui_platform_macos 0.3.0 from crates.io, with three changes in
`src/window.rs` that VoiceOver needs:

1. `a11y_init` tells the new AccessKit adapter whether the window is
   focused. The adapter only learns about focus from key-status and
   first-responder changes, and Box's window is already key when the
   adapter is created. Without this nothing is reported as focused until
   the window loses and regains key status.

2. `GPUIView` answers `accessibilityFocusedUIElement` by asking its
   superview. AccessKit's `SubclassingAdapter` hooks the window's content
   view, but AppKit asks the first responder, which is the `GPUIView`
   inside it. Without this, assistive technology is told the window is
   the focused element, so VoiceOver doesn't follow focus into the
   terminal, the palette or the find bar.

3. `a11y_tree_update` posts a layout change when the focus moves to a node
   that wasn't in the tree before, ahead of AccessKit's own events. This is
   for VoiceOver, which didn't read the focus when a program's interface
   appeared. AccessKit never posts one.

Drop this and the `[patch.crates-io]` entry in `Cargo.toml` once gpui
ships fixes for all three.

### Upstream status

Checked against gpui's `main` in December 2026. Neither change is there
yet.

1. **Focus when the adapter is created.** Not reported on its own. It's
   mentioned in passing in a comment on
   [zed-industries/gpui#201](https://github.com/zed-industries/gpui/issues/201)
   ("one case I haven't seen tested is the very first activation"). The
   change is small and self-contained, so it's a good candidate for its
   own issue or PR. To reproduce it, launch the app while it's frontmost:
   no element reports focus until the window loses and regains key
   status.

2. **`accessibilityFocusedUIElement` on `GPUIView`.** This is
   [zed-industries/gpui#201](https://github.com/zed-industries/gpui/issues/201).
   The fix proposed there is to point the `SubclassingAdapter` at
   `GPUIView` (with `SubclassingAdapter::new`) instead of the content
   view, and [zed-industries/zed#65186](https://github.com/zed-industries/zed/pull/65186)
   reportedly fixes both focus and hit testing. Our change only forwards
   the one method, so hit testing (VoiceOver's touch exploration, Voice
   Control) still lands on the window. Prefer the upstream fix to this one
   when it ships, and drop ours.

### Related gpui issues worked around in Box itself

- **Cached views drop their accessibility nodes:**
  [zed-industries/gpui#200](https://github.com/zed-industries/gpui/issues/200).
  When a view is drawn from its cache, its subtree leaves the
  accessibility tree. Box draws the sidebar uncached while assistive
  technology is connected (see `Workspace::render`). Patches in the
  issue's comments record a cached view's accessibility subtree and
  replay it.
- **Deferred elements leave their accessibility parent.** Not reported
  anywhere we found. A `deferred` element is added to the accessibility
  tree under the window's root rather than its parent, because deferred
  draws are prepainted after the rest of the frame. Deferring the
  sidebar's footer buttons put them outside the workspace's group, and
  VoiceOver then skipped the group. Box uses invisible stand-ins
  (`a11y_proxy`) instead. It has the same cause as #200: prepaint replay
  and deferral ignore `window.a11y`. It could be a comment there.

## gpui (osc508 branch only)

gpui 0.3.0 from crates.io, with two methods added to
`A11ySubtreeBuilder` in `src/window/a11y.rs`, so Box can graft the tree a
program sends with OSC 508 (see `crates/app/src/semantic.rs`) under the
terminal:

1. `push_descendant` adds a synthetic node below another synthetic node,
   rather than directly under the element.
2. `set_active_descendant` reports a synthetic node as focused in place of
   the element, so VoiceOver follows the program's own focus.

## accesskit_macos (osc508 branch only)

accesskit_macos 0.26.3 from crates.io, with one change in `src/node.rs`: a
list option that can be checked is a checkbox rather than static text, so
VoiceOver says "Basil, unchecked, checkbox" instead of just "Basil".
Giving the node the checkbox role in Box would do that too, but AccessKit
doesn't count checkboxes as list items, so the list would lose its
selection. Not reported upstream yet.
