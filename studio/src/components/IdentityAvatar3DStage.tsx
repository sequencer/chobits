import { memo, useEffect, useRef, type JSX } from 'react';
import * as THREE from 'three';
import { OrbitControls } from 'three/examples/jsm/controls/OrbitControls.js';
import { mountIdentityAvatarScene, type MountedAvatarScene } from '../lib/superformulaAvatar';

export interface IdentityAvatar3DStageProps {
  address: string;
  onWebglFailed: () => void;
}

/**
 * Lazy-loaded Three.js WebGL interactive 3D superformula avatar stage.
 * Automatically pauses its animation loop when the browser tab is hidden.
 */
export const IdentityAvatar3DStage = memo(function IdentityAvatar3DStage({
  address,
  onWebglFailed,
}: IdentityAvatar3DStageProps): JSX.Element {
  const stageRef = useRef<HTMLDivElement | null>(null);
  const onFailRef = useRef(onWebglFailed);
  onFailRef.current = onWebglFailed;

  useEffect(() => {
    const stageEl = stageRef.current;
    if (!address || !stageEl) return;

    let rafId = 0;
    let disposed = false;
    let resizeObserver: ResizeObserver | null = null;
    let renderer: THREE.WebGLRenderer | null = null;
    let controls: OrbitControls | null = null;
    let mounted: MountedAvatarScene | null = null;

    const tick = () => {
      if (disposed || !renderer || !controls) return;
      if (typeof document !== 'undefined' && document.hidden) {
        rafId = 0;
        return;
      }
      rafId = window.requestAnimationFrame(tick);
      controls.update();
      renderer.render(scene, camera);
    };

    const onVisibilityChange = () => {
      if (disposed) return;
      if (document.hidden) {
        if (rafId) {
          window.cancelAnimationFrame(rafId);
          rafId = 0;
        }
      } else if (!rafId) {
        tick();
      }
    };

    let scene: THREE.Scene;
    let camera: THREE.PerspectiveCamera;

    try {
      const width = Math.max(stageEl.clientWidth, 148);
      const height = Math.max(stageEl.clientHeight, 148);
      scene = new THREE.Scene();
      camera = new THREE.PerspectiveCamera(40, width / height, 0.1, 100);
      camera.position.set(0, 0.25, 5.15);

      renderer = new THREE.WebGLRenderer({ antialias: true, alpha: false, powerPreference: 'default' });
      renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
      renderer.setSize(width, height);
      Object.assign(renderer, { toneMapping: THREE.ACESFilmicToneMapping, toneMappingExposure: 1.22 });
      stageEl.innerHTML = '';
      stageEl.appendChild(renderer.domElement);

      controls = new OrbitControls(camera, renderer.domElement);
      Object.assign(controls, {
        enableDamping: true,
        dampingFactor: 0.06,
        enablePan: false,
        minDistance: 2.6,
        maxDistance: 9.0,
        autoRotate: true,
        autoRotateSpeed: 1.5,
      });

      const keyLight = new THREE.DirectionalLight(0xffffff, 1.15);
      keyLight.position.set(4, 6, 5);
      scene.add(keyLight);
      mounted = mountIdentityAvatarScene(renderer, scene, address);

      if (typeof ResizeObserver !== 'undefined') {
        resizeObserver = new ResizeObserver(() => {
          if (disposed || !renderer) return;
          const w = Math.max(stageEl.clientWidth, 1);
          const h = Math.max(stageEl.clientHeight, 1);
          camera.aspect = w / h;
          camera.updateProjectionMatrix();
          renderer.setSize(w, h);
        });
        resizeObserver.observe(stageEl);
      }

      if (typeof document !== 'undefined') {
        document.addEventListener('visibilitychange', onVisibilityChange);
      }
      tick();
    } catch {
      onFailRef.current();
    }

    return () => {
      disposed = true;
      if (typeof document !== 'undefined') {
        document.removeEventListener('visibilitychange', onVisibilityChange);
      }
      if (rafId) window.cancelAnimationFrame(rafId);
      resizeObserver?.disconnect();
      controls?.dispose();
      mounted?.dispose();
      renderer?.dispose();
      stageEl.innerHTML = '';
    };
  }, [address]);

  return <div ref={stageRef} className="cb-identity-popover-stage-3d" />;
});
