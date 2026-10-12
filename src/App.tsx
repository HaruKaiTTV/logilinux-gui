import { DevicesPage } from "./pages/DevicesPage";
import { PermissionGuard } from "./components/PermissionGuard";
import { WindowResizeHandles } from "./components/WindowControls";

function App() {
  return (
    <>
      <PermissionGuard>
        <DevicesPage />
      </PermissionGuard>
      <WindowResizeHandles />
    </>
  );
}

export default App;
