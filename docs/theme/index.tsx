// Hod's changes to Rspress's default theme (design/mockups/hod-docs.figcraft).
// Search sits at the top of the sidebar, above the pages it searches, instead
// of in the top bar. On narrow screens the sidebar is the menu drawer, so
// search is in there. A section's first page opens with its illustration.
import { ThemeContext } from '@rspress/core/runtime'
import {
  Layout as BaseLayout,
  Search as BaseSearch,
  IconMoon,
  IconSun,
  type LayoutProps,
  SvgWrapper,
} from '@rspress/core/theme-original'
import { useContext, useEffect, useState } from 'react'
import { Illustration } from './Illustration'

// The top bar renders `Search` from the theme; it gets nothing, so there is
// one search box and one ⌘K handler.
const Search = () => null

const Layout = (props: LayoutProps) => (
  <BaseLayout
    {...props}
    beforeSidebar={
      <div className="hod-sidebar-search">
        <BaseSearch />
      </div>
    }
    beforeDocContent={<Illustration />}
  />
)

// The light/dark switch as a button (Rspress's is a clickable div, which the
// keyboard can't reach). Pressed means dark. The page is rendered ahead of
// time without a theme, so the state is only known once mounted.
const ThemeToggle = ({ narrow = false }: { narrow?: boolean }) => {
  const { theme, setTheme } = useContext(ThemeContext)
  const [mounted, setMounted] = useState(false)
  useEffect(() => setMounted(true), [])
  return (
    <button
      type="button"
      className={narrow ? 'hod-theme-toggle hod-theme-toggle--narrow' : 'hod-theme-toggle'}
      aria-label="Dark theme"
      aria-pressed={mounted ? theme === 'dark' : undefined}
      onClick={() => setTheme?.(theme === 'dark' ? 'light' : 'dark')}
    >
      <SvgWrapper className="hod-theme-toggle__sun" icon={IconSun} fill="currentColor" />
      <SvgWrapper className="hod-theme-toggle__moon" icon={IconMoon} fill="currentColor" />
    </button>
  )
}

// The top bar's switch on wide screens.
const SwitchAppearance = () => <ThemeToggle />

// On narrow screens Rspress shows a hamburger whose sheet holds only the theme
// switch (the site has one sidebar, no top-bar links); show the switch itself.
// The sidebar drawer stays the one menu.
const NavHamburger = () => <ThemeToggle narrow />

export * from '@rspress/core/theme-original'
export { Layout, NavHamburger, Search, SwitchAppearance }
