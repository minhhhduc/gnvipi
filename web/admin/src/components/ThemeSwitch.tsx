import { useContext } from "preact/hooks";
import { ThemeContext } from "./ui";

/** Dark-mode toggle used in the header and page headers. */
export function ThemeSwitch() {
  const { theme, toggle } = useContext(ThemeContext);
  return (
    <button
      type="button"
      class="switch"
      role="switch"
      aria-checked={theme === "dark"}
      aria-label="Toggle dark theme"
      onClick={toggle}
    />
  );
}