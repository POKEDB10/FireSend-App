import { createPortal } from 'react-dom';
import ConnectionSidebar from '../ConnectionSidebar.jsx';

/** The connection panel, drawn into `host`: the shell puts that element at the side or, in Simple mode, in the server pane. */
export default function Sidebar({ host, ...props }) {
  return createPortal(<ConnectionSidebar {...props} />, host);
}
