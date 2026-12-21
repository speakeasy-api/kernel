import { Component, type ReactNode, type RefObject } from "react";
import type { Item } from "../lib/acp";
import { Icon } from "./Icon";

interface Props {
  viewport: RefObject<HTMLDivElement | null>;
  items: Item[];
  children: ReactNode;
}

// Allow for fractional scrollTop while scrollHeight and clientHeight are rounded.
const followDistance = 1;

function nearBottom(node: HTMLDivElement) {
  return node.scrollHeight - node.clientHeight - node.scrollTop <= followDistance;
}

export class TimelineViewport extends Component<Props, { unread: boolean }, boolean> {
  state = { unread: false };
  private following = true;
  private observer?: ResizeObserver;

  componentDidMount() {
    this.toBottom();
    // Composer and banner changes can resize the viewport without new messages.
    this.observer = new ResizeObserver(() => {
      if (this.following) this.toBottom();
    });
    this.observer.observe(this.props.viewport.current!);
  }

  componentWillUnmount() {
    this.observer?.disconnect();
  }

  getSnapshotBeforeUpdate(previous: Props) {
    // Read before React inserts output, even if a scroll event is still pending.
    if (previous.items === this.props.items) return null;
    return nearBottom(this.props.viewport.current!);
  }

  componentDidUpdate(previous: Props, _state: { unread: boolean }, wasNearBottom?: boolean | null) {
    if (wasNearBottom == null) return;
    const items = this.props.items;
    if (wasNearBottom) {
      this.toBottom();
    } else {
      this.following = false;
      const last = items.length - 1;
      const newOutput = items.length >= previous.items.length && items[last] !== previous.items[last];
      if (!this.state.unread && newOutput) {
        this.setState({ unread: true });
      }
    }
  }

  private toBottom = () => {
    const node = this.props.viewport.current!;
    this.following = true;
    node.scrollTop = node.scrollHeight;
    if (this.state.unread) this.setState({ unread: false });
  };

  private onScroll = () => {
    this.following = nearBottom(this.props.viewport.current!);
    if (this.following && this.state.unread) this.setState({ unread: false });
  };

  render() {
    return (
      <div className="timeline-wrap">
        <div className="timeline" ref={this.props.viewport} onScroll={this.onScroll}>
          {this.props.children}
        </div>
        {this.state.unread && (
          <button className="jump" title="Jump to latest" aria-label="Jump to latest" onClick={this.toBottom}>
            <Icon name="down" />
          </button>
        )}
      </div>
    );
  }
}
