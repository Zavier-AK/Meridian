/**
 * Whether a key press belongs to an input method still composing a word (Japanese,
 * Chinese, Korean): its Enter confirms the word and must not send the message. WebKit,
 * which the Mac app runs in, reports that Enter with `isComposing` false but key code
 * 229, so both are checked.
 */
export function isComposing(event: { isComposing?: boolean; keyCode?: number }): boolean {
  return Boolean(event.isComposing) || event.keyCode === 229;
}
