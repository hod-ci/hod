// Hod's changes to Rspress's default theme (design/mockups/hod-docs.figcraft).
// Search sits at the top of the sidebar, above the pages it searches, instead
// of in the top bar. On narrow screens the sidebar is the menu drawer, so
// search is in there.
import {
  Layout as BaseLayout,
  Search as BaseSearch,
  type LayoutProps,
} from '@rspress/core/theme-original'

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
  />
)

export * from '@rspress/core/theme-original'
export { Layout, Search }
