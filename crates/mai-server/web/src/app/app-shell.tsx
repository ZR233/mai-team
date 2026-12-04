import { Outlet } from "react-router-dom"

import { AppSidebar } from "@/app/app-sidebar"
import { SidebarInset, SidebarProvider } from "@/components/ui/sidebar"
import { TooltipProvider } from "@/components/ui/tooltip"

export function AppShell() {
  return (
    <TooltipProvider>
      <SidebarProvider>
        <a href="#workspace-main" className="sr-only z-50 rounded-md bg-background p-2 focus:not-sr-only focus:absolute focus:left-3 focus:top-3">Skip to workspace</a>
        <AppSidebar />
        <SidebarInset id="workspace-main" tabIndex={-1} className="h-svh min-w-0 overflow-hidden bg-background">
          <Outlet />
        </SidebarInset>
      </SidebarProvider>
    </TooltipProvider>
  )
}
