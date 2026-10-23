/**
 * CollabVNC Frontend
 * Modern TypeScript + HTML5 Canvas + WebSocket Client
 */

import { invoke } from '@tauri-apps/api/tauri';
import { open } from '@tauri-apps/api/dialog';
import { listen } from '@tauri-apps/api/event';
import { default as TauriCommand } from './commands';
import type { ConnectionConfig, Annotation } from './types';

// ============================================================================
// TYPES
// ============================================================================

interface CursorInfo {
    id: string;
    x: number;
    y: number;
    color: string;
    name: string;
}

interface ChatMessage {
    id: string;
    client_id: string;
    name: string;
    message: string;
    timestamp: number;
}

interface SessionInfo {
    id: string;
    host: string;
    port: number;
    display: string;
    width: number;
    height: number;
}

interface WebSocketMessage {
    type: string;
    data: unknown;
}

// ============================================================================
// STATE MANAGEMENT
// ============================================================================

class AppState {
    private static instance: AppState;
    private state: {
        connection: {
            isConnected: boolean;
            sessionInfo: SessionInfo | null;
            config: ConnectionConfig;
            quality: 'low' | 'medium' | 'high';
        };
        cursor: {
            scale: number;
            offsetX: number;
            offsetY: number;
            canvasWidth: number;
            canvasHeight: number;
        };
        tools: {
            current: 'cursor' | 'pan' | 'hand' | 'text' | 'rectangle' | 'line' | 'arrow' | 'freehand' | 'eraser';
            size: number;
            color: string;
            isDrawing: boolean;
            startX: number;
            startY: number;
        };
        annotations: Annotation[];
        cursors: Map<string, CursorInfo>;
        messages: ChatMessage[];
        clientName: string;
        qualityScores: number[];
    };

    private constructor() {
        this.state = {
            connection: {
                isConnected: false,
                sessionInfo: null,
                config: {
                    host: 'localhost',
                    port: 5900,
                    display: ':0',
                    username: undefined,
                    password: undefined,
                    quality: 'medium',
                },
                quality: 'medium',
            },
            cursor: {
                scale: 1,
                offsetX: 0,
                offsetY: 0,
                canvasWidth: 0,
                canvasHeight: 0,
            },
            tools: {
                current: 'cursor',
                size: 3,
                color: '#58a6ff',
                isDrawing: false,
                startX: 0,
                startY: 0,
            },
            annotations: [],
            cursors: new Map(),
            messages: [],
            clientName: this.generateClientName(),
            qualityScores: [],
        };
    }

    public static getInstance(): AppState {
        if (!AppState.instance) {
            AppState.instance = new AppState();
        }
        return AppState.instance;
    }

    private generateClientName(): string {
        const colors = ['#58a6ff', '#238636', '#da3633', '#d29922', '#1f6feb', '#f0f6fc', '#f85149'];
        return `User ${Math.floor(Math.random() * 1000)}`;
    }

    public get<T extends keyof this.state>(key: T): this.state[T] {
        return this.state[key];
    }

    public set<T extends keyof this.state>(key: T, value: this.state[T]): void {
        this.state[key] = value;
    }

    public getClientColor(): string {
        const colorIndex = this.state.clientName.charCodeAt(this.state.clientName.length - 1) % 7;
        return ['#58a6ff', '#238636', '#da3633', '#d29922', '#1f6feb', '#f0f6fc', '#f85149'][colorIndex];
    }

    public getCursorColor(clientId: string): string {
        const hash = clientId.split('').reduce((acc, char) => acc + char.charCodeAt(0), 0);
        return ['#58a6ff', '#238636', '#da3633', '#d29922', '#1f6feb', '#f0f6fc', '#f85149'][hash % 7];
    }
}

// ============================================================================
// CANVAS RENDERER
// ============================================================================

class CanvasRenderer {
    private mainCanvas: HTMLCanvasElement;
    private annotationCanvas: HTMLCanvasElement;
    private mainCtx: CanvasRenderingContext2D;
    private annotationCtx: CanvasRenderingContext2D;
    private vncCanvas: HTMLCanvasElement;
    private vncCtx: CanvasRenderingContext2D;

    constructor() {
        this.mainCanvas = document.getElementById('vnc-canvas') as HTMLCanvasElement;
        this.annotationCanvas = document.getElementById('annotation-canvas') as HTMLCanvasElement;
        this.mainCtx = this.mainCanvas.getContext('2d') as CanvasRenderingContext2D;
        this.annotationCtx = this.annotationCanvas.getContext('2d') as CanvasRenderingContext2D;
        this.vncCanvas = document.getElementById('vnc-canvas') as HTMLCanvasElement;
        this.vncCtx = this.vncCanvas.getContext('2d') as CanvasRenderingContext2D;
    }

    public resize(width: number, height: number): void {
        const container = this.mainCanvas.parentElement;
        if (!container) return;

        const containerWidth = container.clientWidth;
        const containerHeight = container.clientHeight;

        // Calculate scale to fit canvas in container
        const scale = Math.min(containerWidth / width, containerHeight / height, 1);

        // Set canvas dimensions
        this.mainCanvas.width = width;
        this.mainCanvas.height = height;
        this.annotationCanvas.width = width;
        this.annotationCanvas.height = height;
        this.vncCanvas.width = width;
        this.vncCanvas.height = height;

        // Scale canvas to fit container
        this.mainCanvas.style.width = `${width * scale}px`;
        this.mainCanvas.style.height = `${height * scale}px`;
        this.annotationCanvas.style.width = `${width * scale}px`;
        this.annotationCanvas.style.height = `${height * scale}px`;

        const appState = AppState.getInstance();
        appState.set('cursor', {
            ...appState.get('cursor'),
            scale,
            canvasWidth: width,
            canvasHeight: height,
        });

        // Clear annotation canvas
        this.annotationCtx.clearRect(0, 0, width, height);

        // Draw grid background
        this.drawGrid(width, height);
    }

    private drawGrid(width: number, height: number): void {
        const gridSize = 50;
        this.annotationCtx.strokeStyle = 'rgba(88, 166, 255, 0.1)';
        this.annotationCtx.lineWidth = 1;

        for (let x = 0; x <= width; x += gridSize) {
            this.annotationCtx.beginPath();
            this.annotationCtx.moveTo(x, 0);
            this.annotationCtx.lineTo(x, height);
            this.annotationCtx.stroke();
        }

        for (let y = 0; y <= height; y += gridSize) {
            this.annotationCtx.beginPath();
            this.annotationCtx.moveTo(0, y);
            this.annotationCtx.lineTo(width, y);
            this.annotationCtx.stroke();
        }
    }

    public drawFrame(imageData: ImageData): void {
        this.mainCtx.putImageData(imageData, 0, 0);
    }

    public drawCursor(x: number, y: number, color: string, name: string): void {
        const container = this.mainCanvas.parentElement;
        if (!container) return;

        const appState = AppState.getInstance();
        const { scale, canvasWidth, canvasHeight } = appState.get('cursor');

        const screenX = x * scale;
        const screenY = y * scale;

        // Check if cursor is within canvas bounds
        if (screenX < 0 || screenX > canvasWidth * scale || screenY < 0 || screenY > canvasHeight * scale) {
            return;
        }

        const cursorElement = document.createElement('div');
        cursorElement.className = `collab-cursor cursor-${color.replace('#', '')}`;
        cursorElement.style.left = `${screenX}px`;
        cursorElement.style.top = `${screenY}px`;

        // Create cursor SVG
        cursorElement.innerHTML = `
            <svg viewBox="0 0 24 24" fill="${color}">
                <path d="M5.65376 12.4563C5.33693 12.7351 5.33693 13.2149 5.65376 13.4937L11.0099 18.0297C11.5431 18.4834 12.3836 18.1025 12.3836 17.398L12.3836 9.62711C12.3836 8.92263 11.5431 8.54171 11.0099 8.99546L5.65376 12.4563Z"/>
            </svg>
            <span class="cursor-label" style="background: ${color};">${name}</span>
        `;

        document.body.appendChild(cursorElement);

        // Store cursor info
        const appState = AppState.getInstance();
        const cursors = appState.get('cursors');
        cursors.set(name, { id: name, x, y, color, name });
        appState.set('cursors', cursors);
    }

    public updateCursor(name: string, x: number, y: number): void {
        const appState = AppState.getInstance();
        const cursors = appState.get('cursors');
        const cursor = cursors.get(name);

        if (!cursor) return;

        const container = this.mainCanvas.parentElement;
        if (!container) return;

        const { scale, canvasWidth, canvasHeight } = appState.get('cursor');

        const screenX = x * scale;
        const screenY = y * scale;

        // Check if cursor is within canvas bounds
        if (screenX < 0 || screenX > canvasWidth * scale || screenY < 0 || screenY > canvasHeight * scale) {
            return;
        }

        const cursorElement = document.querySelector(`.collab-cursor.cursor-${cursor.color.replace('#', '')}`) as HTMLElement;
        if (cursorElement) {
            cursorElement.style.left = `${screenX}px`;
            cursorElement.style.top = `${screenY}px`;
        }

        cursors.set(name, { ...cursor, x, y });
        appState.set('cursors', cursors);
    }

    public clearCursor(name: string): void {
        const appState = AppState.getInstance();
        const cursors = appState.get('cursors');
        cursors.delete(name);
        appState.set('cursors', cursors);

        const cursorElement = document.querySelector(`.collab-cursor.cursor-${name.replace('#', '')}`) as HTMLElement;
        if (cursorElement) {
            cursorElement.remove();
        }
    }

    public clearAllCursors(): void {
        document.querySelectorAll('.collab-cursor').forEach(el => el.remove());
        const appState = AppState.getInstance();
        appState.set('cursors', new Map());
    }

    public drawAnnotation(annotation: Annotation): void {
        const ctx = this.annotationCtx;
        ctx.strokeStyle = annotation.color;
        ctx.lineWidth = AppState.getInstance().get('tools').size;
        ctx.lineCap = 'round';
        ctx.lineJoin = 'round';

        switch (annotation.type) {
            case 'text':
                ctx.fillStyle = annotation.color;
                ctx.font = `${AppState.getInstance().get('tools').size * 5}px sans-serif`;
                ctx.fillText(annotation.text, annotation.x, annotation.y);
                break;

            case 'rectangle':
                ctx.strokeRect(annotation.x, annotation.y, annotation.width, annotation.height);
                break;

            case 'line':
                ctx.beginPath();
                ctx.moveTo(annotation.x, annotation.y);
                ctx.lineTo(annotation.x + annotation.width, annotation.y + annotation.height);
                ctx.stroke();
                break;

            case 'arrow':
                this.drawArrow(ctx, annotation.x, annotation.y, annotation.x + annotation.width, annotation.y + annotation.height);
                break;

            case 'freehand':
                if (annotation.points && annotation.points.length > 1) {
                    ctx.beginPath();
                    ctx.moveTo(annotation.points[0].x, annotation.points[0].y);
                    for (let i = 1; i < annotation.points.length; i++) {
                        ctx.lineTo(annotation.points[i].x, annotation.points[i].y);
                    }
                    ctx.stroke();
                }
                break;
        }
    }

    private drawArrow(ctx: CanvasRenderingContext2D, fromX: number, fromY: number, toX: number, toY: number): void {
        const headLength = 20;
        const dx = toX - fromX;
        const dy = toY - fromY;
        const angle = Math.atan2(dy, dx);

        ctx.beginPath();
        ctx.moveTo(fromX, fromY);
        ctx.lineTo(toX, toY);
        ctx.lineTo(toX - headLength * Math.cos(angle - Math.PI / 6), toY - headLength * Math.sin(angle - Math.PI / 6));
        ctx.moveTo(toX, toY);
        ctx.lineTo(toX - headLength * Math.cos(angle + Math.PI / 6), toY - headLength * Math.sin(angle + Math.PI / 6));
        ctx.stroke();
    }

    public clearAnnotations(): void {
        this.annotationCtx.clearRect(0, 0, this.annotationCanvas.width, this.annotationCanvas.height);
    }

    public clearAll(): void {
        this.mainCtx.clearRect(0, 0, this.mainCanvas.width, this.mainCanvas.height);
        this.annotationCtx.clearRect(0, 0, this.annotationCanvas.width, this.annotationCanvas.height);
        this.clearAllCursors();
    }
}

// ============================================================================
// WEBSOCKET CLIENT
// ============================================================================

class WebSocketClient {
    private ws: WebSocket | null = null;
    private reconnectAttempts = 0;
    private maxReconnectAttempts = 10;
    private reconnectDelay = 1000;
    private heartbeatInterval: number | null = null;

    public connect(sessionId: string): Promise<void> {
        return new Promise((resolve, reject) => {
            try {
                // Replace 'ws://localhost:8080' with actual relay server URL
                this.ws = new WebSocket(`ws://localhost:8080/${sessionId}`);

                this.ws.onopen = () => {
                    console.log('WebSocket connected');
                    this.reconnectAttempts = 0;
                    this.startHeartbeat();
                    resolve();
                };

                this.ws.onmessage = (event) => {
                    try {
                        const message: WebSocketMessage = JSON.parse(event.data);
                        this.handleMessage(message);
                    } catch (error) {
                        console.error('Failed to parse message:', error);
                    }
                };

                this.ws.onclose = () => {
                    console.log('WebSocket disconnected');
                    this.stopHeartbeat();
                    this.attemptReconnect(sessionId);
                };

                this.ws.onerror = (error) => {
                    console.error('WebSocket error:', error);
                    reject(error);
                };
            } catch (error) {
                reject(error);
            }
        });
    }

    private startHeartbeat(): void {
        this.heartbeatInterval = window.setInterval(() => {
            if (this.ws && this.ws.readyState === WebSocket.OPEN) {
                this.ws.send(JSON.stringify({ type: 'ping' }));
            }
        }, 30000);
    }

    private stopHeartbeat(): void {
        if (this.heartbeatInterval) {
            clearInterval(this.heartbeatInterval);
            this.heartbeatInterval = null;
        }
    }

    private attemptReconnect(sessionId: string): void {
        if (this.reconnectAttempts < this.maxReconnectAttempts) {
            this.reconnectAttempts++;
            const delay = this.reconnectDelay * this.reconnectAttempts;

            console.log(`Attempting to reconnect in ${delay}ms...`);

            setTimeout(() => {
                this.connect(sessionId).catch(console.error);
            }, delay);
        } else {
            console.error('Max reconnect attempts reached');
            this.onReconnectFailed();
        }
    }

    private handleMessage(message: WebSocketMessage): void {
        switch (message.type) {
            case 'cursor':
                this.handleCursorMessage(message.data as CursorInfo);
                break;

            case 'chat':
                this.handleChatMessage(message.data as ChatMessage);
                break;

            case 'annotation':
                this.handleAnnotationMessage(message.data as Annotation);
                break;

            case 'pong':
                // Heartbeat response
                break;

            default:
                console.warn('Unknown message type:', message.type);
        }
    }

    private handleCursorMessage(cursor: CursorInfo): void {
        const renderer = CanvasRenderer.getInstance();
        renderer.drawCursor(cursor.x, cursor.y, cursor.color, cursor.name);
    }

    private handleChatMessage(message: ChatMessage): void {
        const appState = AppState.getInstance();
        const messages = appState.get('messages');
        messages.push(message);
        appState.set('messages', messages);
    }

    private handleAnnotationMessage(annotation: Annotation): void {
        const renderer = CanvasRenderer.getInstance();
        renderer.drawAnnotation(annotation);

        const appState = AppState.getInstance();
        const annotations = appState.get('annotations');
        annotations.push(annotation);
        appState.set('annotations', annotations);
    }

    private onReconnectFailed(): void {
        // Show error notification
        this.showNotification('Connection lost. Please reconnect.', 'error');
    }

    public sendCursorUpdate(x: number, y: number): void {
        if (this.ws && this.ws.readyState === WebSocket.OPEN) {
            this.ws.send(JSON.stringify({
                type: 'cursor',
                data: {
                    x,
                    y,
                },
            }));
        }
    }

    public sendChatMessage(message: string): void {
        if (this.ws && this.ws.readyState === WebSocket.OPEN) {
            this.ws.send(JSON.stringify({
                type: 'chat',
                data: {
                    message,
                },
            }));
        }
    }

    public sendAnnotation(annotation: Annotation): void {
        if (this.ws && this.ws.readyState === WebSocket.OPEN) {
            this.ws.send(JSON.stringify({
                type: 'annotation',
                data: annotation,
            }));
        }
    }

    public disconnect(): void {
        this.stopHeartbeat();
        if (this.ws) {
            this.ws.close();
            this.ws = null;
        }
    }

    private showNotification(message: string, type: 'success' | 'error' | 'info'): void {
        const container = document.querySelector('.notification-container') as HTMLElement;
        if (!container) return;

        const notification = document.createElement('div');
        notification.className = `notification ${type}`;

        const icons = {
            success: '<svg width="20" height="20" fill="none" stroke="currentColor" viewBox="0 0 24 24"><path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M9 12l2 2 4-4m6 2a9 9 0 11-18 0 9 9 0 0118 0z"/></svg>',
            error: '<svg width="20" height="20" fill="none" stroke="currentColor" viewBox="0 0 24 24"><path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M12 8v4m0 4h.01M21 12a9 9 0 11-18 0 9 9 0 0118 0z"/></svg>',
            info: '<svg width="20" height="20" fill="none" stroke="currentColor" viewBox="0 0 24 24"><path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M13 16h-1v-4h-1m1-4h.01M21 12a9 9 0 11-18 0 9 9 0 0118 0z"/></svg>',
        };

        notification.innerHTML = `
            ${icons[type]}
            <span class="notification-message">${message}</span>
            <button class="notification-close">
                <svg width="16" height="16" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                    <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M6 18L18 6M6 6l12 12"/>
                </svg>
            </button>
        `;

        container.appendChild(notification);

        // Auto-remove after 5 seconds
        setTimeout(() => {
            notification.remove();
        }, 5000);
    }
}

// ============================================================================
// MAIN APP
// ============================================================================

class App {
    private renderer: CanvasRenderer;
    private wsClient: WebSocketClient;
    private appState: AppState;
    private connectionModal: HTMLElement;
    private loadingOverlay: HTMLElement;
    private errorOverlay: HTMLElement;

    constructor() {
        this.renderer = CanvasRenderer.getInstance();
        this.wsClient = new WebSocketClient();
        this.appState = AppState.getInstance();

        this.connectionModal = document.getElementById('connection-modal') as HTMLElement;
        this.loadingOverlay = document.getElementById('loading-overlay') as HTMLElement;
        this.errorOverlay = document.getElementById('error-overlay') as HTMLElement;

        this.init();
    }

    private async init(): Promise<void> {
        // Event Listeners
        document.getElementById('connect-button')?.addEventListener('click', () => this.handleConnect());
        document.getElementById('cancel-connection')?.addEventListener('click', () => this.closeConnectionModal());
        document.getElementById('disconnect-btn')?.addEventListener('click', () => this.handleDisconnect());
        document.getElementById('settings-btn')?.addEventListener('click', () => this.handleSettings());
        document.getElementById('clear-annotations')?.addEventListener('click', () => this.handleClearAnnotations());

        // Toolbar tools
        const toolButtons = document.querySelectorAll('.tool-btn');
        toolButtons.forEach(btn => {
            btn.addEventListener('click', () => {
                const toolId = btn.id.replace('tool-', '');
                this.setTool(toolId as any);
                toolButtons.forEach(b => b.classList.remove('active'));
                btn.classList.add('active');
            });
        });

        // Color picker
        const colorOptions = document.querySelectorAll('.color-option');
        colorOptions.forEach(option => {
            option.addEventListener('click', () => {
                const color = option.getAttribute('data-color');
                this.setToolColor(color!);
                colorOptions.forEach(o => o.classList.remove('active'));
                option.classList.add('active');
            });
        });

        // Stroke size
        const strokeSlider = document.getElementById('stroke-size') as HTMLInputElement;
        strokeSlider?.addEventListener('input', (e) => {
            const size = parseInt((e.target as HTMLInputElement).value);
            this.setToolSize(size);
        });

        // Zoom controls
        document.getElementById('zoom-in')?.addEventListener('click', () => this.zoomIn());
        document.getElementById('zoom-out')?.addEventListener('click', () => this.zoomOut());

        // Resize handler
        window.addEventListener('resize', () => this.handleResize());

        // Initialize canvas
        this.handleResize();

        // Show connection modal
        this.openConnectionModal();
    }

    private async handleConnect(): Promise<void> {
        const host = (document.getElementById('host-input') as HTMLInputElement)?.value;
        const port = parseInt((document.getElementById('port-input') as HTMLInputElement)?.value);
        const display = (document.getElementById('display-input') as HTMLInputElement)?.value;
        const username = (document.getElementById('username-input') as HTMLInputElement)?.value;
        const password = (document.getElementById('password-input') as HTMLInputElement)?.value;
        const quality = (document.getElementById('quality-select') as HTMLSelectElement)?.value;

        if (!host || !port || !display) {
            this.showError('Please fill in all required fields');
            return;
        }

        // Hide connection modal
        this.closeConnectionModal();

        // Show loading overlay
        this.loadingOverlay.classList.remove('hidden');

        try {
            const config: ConnectionConfig = {
                host,
                port,
                display,
                username: username || undefined,
                password: password || undefined,
                quality,
            };

            // Connect to VNC
            const sessionInfo = await TauriCommand.connectVNC(config, this.appState);

            // Update session info
            this.appState.set('connection', {
                ...this.appState.get('connection'),
                isConnected: true,
                sessionInfo,
                config,
                quality,
            });

            // Update UI
            document.getElementById('session-id')!.textContent = sessionInfo.id;
            document.getElementById('remote-host')!.textContent = `${host}:${port}`;
            document.getElementById('resolution')!.textContent = `${sessionInfo.width}x${sessionInfo.height}`;

            // Enable disconnect button
            document.getElementById('disconnect-btn')!.disabled = false;

            // Connect to WebSocket relay
            await this.wsClient.connect(sessionInfo.id);

            // Start cursor tracking
            this.startCursorTracking();

            // Hide loading overlay
            this.loadingOverlay.classList.add('hidden');

            // Show success notification
            this.showNotification('Connected successfully!', 'success');

        } catch (error) {
            console.error('Connection failed:', error);
            this.loadingOverlay.classList.add('hidden');
            this.showError('Failed to connect. Please check your network and try again.');
        }
    }

    private async handleDisconnect(): Promise<void> {
        try {
            await TauriCommand.disconnectVnc(this.appState);
            this.wsClient.disconnect();
            this.stopCursorTracking();

            // Reset UI
            this.appState.set('connection', {
                ...this.appState.get('connection'),
                isConnected: false,
                sessionInfo: null,
            });

            document.getElementById('disconnect-btn')!.disabled = true;
            this.renderer.clearAll();
            this.showNotification('Disconnected', 'info');

        } catch (error) {
            console.error('Disconnect failed:', error);
            this.showError('Failed to disconnect');
        }
    }

    private closeConnectionModal(): void {
        this.connectionModal.classList.remove('active');
    }

    private openConnectionModal(): void {
        this.connectionModal.classList.add('active');
    }

    private handleSettings(): void {
        // TODO: Implement settings modal
        this.showNotification('Settings coming soon!', 'info');
    }

    private handleClearAnnotations(): void {
        this.renderer.clearAnnotations();

        const annotations = this.appState.get('annotations');
        annotations.length = 0;
        this.appState.set('annotations', annotations);

        this.showNotification('Annotations cleared', 'success');
    }

    private handleResize(): void {
        if (this.appState.get('connection').isConnected && this.appState.get('connection').sessionInfo) {
            const sessionInfo = this.appState.get('connection').sessionInfo!;
            this.renderer.resize(sessionInfo.width, sessionInfo.height);
        }
    }

    private setTool(tool: 'cursor' | 'pan' | 'hand' | 'text' | 'rectangle' | 'line' | 'arrow' | 'freehand' | 'eraser'): void {
        this.appState.set('tools', {
            ...this.appState.get('tools'),
            current: tool,
            isDrawing: false,
        });
    }

    private setToolColor(color: string): void {
        this.appState.set('tools', {
            ...this.appState.get('tools'),
            color,
        });
    }

    private setToolSize(size: number): void {
        this.appState.set('tools', {
            ...this.appState.get('tools'),
            size,
        });
    }

    private zoomIn(): void {
        const currentZoom = this.appState.get('cursor').scale;
        this.appState.set('cursor', {
            ...this.appState.get('cursor'),
            scale: Math.min(currentZoom * 1.2, 2),
        });
        this.updateZoomLevel();
    }

    private zoomOut(): void {
        const currentZoom = this.appState.get('cursor').scale;
        this.appState.set('cursor', {
            ...this.appState.get('cursor'),
            scale: Math.max(currentZoom / 1.2, 0.3),
        });
        this.updateZoomLevel();
    }

    private updateZoomLevel(): void {
        const zoom = this.appState.get('cursor').scale;
        document.getElementById('zoom-level')!.textContent = `${Math.round(zoom * 100)}%`;
    }

    private startCursorTracking(): void {
        // Simulate cursor tracking (would connect to actual VNC in production)
        let lastPosition = { x: 0, y: 0 };

        setInterval(() => {
            if (!this.appState.get('connection').isConnected) return;

            // Simulate cursor movement
            const sessionInfo = this.appState.get('connection').sessionInfo!;
            const newX = Math.floor(Math.random() * sessionInfo.width);
            const newY = Math.floor(Math.random() * sessionInfo.height);

            this.wsClient.sendCursorUpdate(newX, newY);
        }, 100);
    }

    private stopCursorTracking(): void {
        // Clear interval
    }

    private showError(title: string, message?: string): void {
        this.errorOverlay.querySelector('.error-title')!.textContent = title;
        this.errorOverlay.querySelector('.error-message')!.textContent = message || '';
        this.errorOverlay.classList.add('active');
    }

    private showNotification(message: string, type: 'success' | 'error' | 'info'): void {
        this.wsClient.showNotification(message, type);
    }
}

// ============================================================================
// INITIALIZE
// ============================================================================

let app: App;

// Wait for DOM to be ready
if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', () => {
        app = new App();
    });
} else {
    app = new App();
}