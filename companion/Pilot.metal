#include <metal_stdlib>
using namespace metal;

// All shader positions are in Cocoa points measured from the top left.
// Only the small rectangle enclosing this frame's active geometry is rasterized.
struct PilotFrame {
    float4 extent;      // logical viewport, device pixels per point, opacity
    float4 pointer;     // x, y, scale, roll
    float4 target;      // x, y, width, height
    float4 action;      // mode, age, target approach, ripple progress
    float4 source;      // drag origin, drag sag, motion enabled
    float4 tail;        // recent cursor position, corners owned by guide, reserved
};
struct Varying { float4 pos [[position]]; };
vertex Varying pilotVertex(uint index [[vertex_id]]) {
    float2 p=float2((index<<1)&2,index&2);
    return {float4(p*2.0-1.0,0,1)};
}
float lineDistance(float2 p,float2 a,float2 b){
    float2 ab=b-a;
    return length((p-a)-ab*clamp(dot(p-a,ab)/max(dot(ab,ab),.0001),0.,1.));
}
float edge(float d,float aa){return 1.-smoothstep(-aa,aa,d);}
// Exact distance to a triangle, negative inside. Its outline stays even at sharp corners.
float triangle(float2 p,float2 a,float2 b,float2 c){
    float2 e0=b-a,e1=c-b,e2=a-c,v0=p-a,v1=p-b,v2=p-c;
    float2 q0=v0-e0*clamp(dot(v0,e0)/dot(e0,e0),0.,1.);
    float2 q1=v1-e1*clamp(dot(v1,e1)/dot(e1,e1),0.,1.);
    float2 q2=v2-e2*clamp(dot(v2,e2)/dot(e2,e2),0.,1.);
    float turn=sign(e0.x*e2.y-e0.y*e2.x);
    float2 d=min(min(float2(dot(q0,q0),turn*(v0.x*e0.y-v0.y*e0.x)),
                     float2(dot(q1,q1),turn*(v1.x*e1.y-v1.y*e1.x))),
                     float2(dot(q2,q2),turn*(v2.x*e2.y-v2.y*e2.x)));
    return -sqrt(d.x)*sign(d.y);
}
float4 over(float4 prev,float3 color,float mask){ return prev*(1.-mask)+float4(color,1.)*mask; }
fragment float4 pilotFragment(Varying in [[stage_in]], constant PilotFrame &f [[buffer(0)]]) {
    float2 p=in.pos.xy/f.extent.z;
    float aa=.72/max(.75,f.extent.z);
    float4 o=0;
    const float3 blue=float3(.39,.825,1.), pink=float3(1.,.657,.802), violet=float3(.732,.654,1.);
    const float3 ink=float3(.076,.068,.125), paper=float3(.99,.99,1.);
    int mode=int(f.action.x+.5);
    float2 pointer=f.pointer.xy;
    float age=f.action.y;
    float2 halfSize=f.target.zw*.5;
    bool motion=f.source.w>.5;
    if (mode!=3 && mode!=4 && mode!=5 && mode!=8 && motion) {
        float2 v=f.tail.xy-pointer;
        float l=length(v);
        if(l>4.){
            float2 end=pointer+v*min(1.,93./l);
            float t=clamp(dot(p-pointer,end-pointer)/max(1.,length_squared(end-pointer)),0.,1.);
            float d=lineDistance(p,pointer,end);
            float opacity=.84*(1.-t)*smoothstep(4.,16.,l);
            o=over(o,ink,opacity*edge(d-(2.2-t),aa));
            o=over(o,violet,opacity*edge(d-(1.1-.75*t),aa));
        }
    }
    if(f.target.z>0. && f.action.z>0.){
        float2 center=f.target.xy+halfSize;
        float2 q=abs(p-center);
        float2 c=halfSize+(4.+9.*pow(1.-f.action.z,2.));
        float len=clamp(min(c.x,c.y)*.47,5.,11.);
        float d=min(lineDistance(q,c,c-float2(len,0)),lineDistance(q,c,c-float2(0,len)));
        if (f.tail.z<.5) {
            o=over(o,ink,.88*f.action.z*edge(d-1.65,aa));
            o=over(o,blue,f.action.z*edge(d-.84,aa));
        }
        if(mode==7 || mode==8) {
            // The underline and end cap sit outside the text. They show
            // activity only. Success is confirmed separately by the engine.
            float left=f.target.x+.5;
            float width=max(2.,f.target.z-1.);
            float u=motion?smoothstep(0.,.38,age):1.;
            float y=f.target.y+f.target.w+2.;
            float end=left+width*u;
            float d=lineDistance(p,float2(left,y),float2(end,y));
            float opacity=mode==8?.70:.92;
            o=over(o,ink,opacity*edge(d-1.85,aa));
            o=over(o,pink,opacity*edge(d-.87,aa));
            if (u>.02 && u<1.){
                float dotRadius=3.05+.3*sin(32.*age);
                o=over(o,ink,edge(length(p-float2(end,y))-dotRadius-1.,aa));
                o=over(o,paper,edge(length(p-float2(end,y))-dotRadius,aa));
            }
            if(mode==8) {
                // Three blue marks move in sequence across each keycap.
                float2 badge=p-float2(f.target.x+f.target.z-11.,y);
                float2 outside=abs(badge)-float2(10.,4.1);
                float plate=length(max(outside,0.))+min(max(outside.x,outside.y),0.)-3.;
                o=over(o,paper,edge(plate-.9,aa));
                o=over(o,ink,edge(plate,aa));
                for (int k=0;k<3;k++) {
                    float t=motion?smoothstep(.04,.23,age-.065*float(k)):1.;
                    float2 pos=float2(-5.+5.*k,0.);
                    o=over(o,k==0?blue:k==1?paper:pink,edge(length(badge-pos)-1.7*t,aa)*t);
                }
            }
        }
        if(mode==4 && all(q<=halfSize)){
            float u=clamp(age/.54,0.,1.);
            float scanY=f.target.y+f.target.w*u;
            float fade=sin(u*3.14159);
            o=over(o,ink,.62*fade*edge(abs(p.y-scanY)-1.12,aa));
            o=over(o,blue,fade*edge(abs(p.y-scanY)-.55,aa));
        }
    }
    if(mode==3){
        float2 a=f.source.xy,b=pointer;
        float2 ab=b-a;
        float t=clamp(dot(p-a,ab)/max(dot(ab,ab),1.),0.,1.);
        float2 sag=float2(0,f.source.z*4.*t*(1.-t));
        float d=lineDistance(p-sag,a,b);
        o=over(o,ink,.86*edge(d-1.48,aa));
        o=over(o,blue,edge(d-.7,aa));
        o=over(o,ink,edge(length(p-a)-4.8,aa));
        o=over(o,blue,edge(length(p-a)-3.4,aa));
    }
    if(mode==8){return o*f.extent.w;}
    if(mode==7 && age>.105){
        // A springy text caret per field, with three small pulses for typing.
        float touch=motion?smoothstep(.105,.2,age):1.;
        float press=motion?sin(2.*3.14159*clamp((age-.1)/.14,0.,3.)):0.;
        float2 caret=float2(f.target.x+f.target.z-11.,f.target.y+min(13.,halfSize.y));
        float2 q=abs(p-mix(pointer,caret,touch));
        float h=8.+1.4*press;
        float bar=min(lineDistance(q,float2(0),float2(0,h)),lineDistance(q,float2(0,h),float2(4.,h)));
        o=over(o,ink,touch*edge(bar-2.35,aa));
        o=over(o,blue,touch*edge(bar-1.05,aa));
        if(touch>.98){return o*f.extent.w;}
    }
    if(mode==2 && f.action.w>0. && f.action.w<1.){
        float t=f.action.w;
        float d=abs(length(p-pointer)-(3.+23.*t*(2.-t)));
        for (int k=0;k<5;k++) {
            float a=3.04+.57*float(k);
            float2 v=float2(cos(a),sin(a));
            float speed=10.+min(1.,t*1.65)*16.;
            float ray=lineDistance(p,pointer+speed*v,pointer+(speed+6.*(1.-t))*v);
            float opacity=smoothstep(.0,.15,t)*(1.-smoothstep(.5,1.,t));
            o=over(o,ink,opacity*edge(ray-1.95,aa));
            o=over(o,k%2==0?pink:blue,opacity*edge(ray-.93,aa));
        }
        o=over(o,ink,(1.-t)*edge(d-1.4,aa));
        o=over(o,pink,(1.-t)*edge(d-.8,aa));
    }
    if(mode==9){
        // Still working: a slow ripple from the tip while the model thinks.
        float t=fract(age/1.5);
        float d=abs(length(p-pointer)-(7.+22.*t));
        o=over(o,ink,.45*(1.-t)*edge(d-2.,aa));
        o=over(o,violet,.95*(1.-t)*edge(d-1.1,aa));
    }
    if(mode==5){
        float2 d=abs(p-pointer);
        float bars=max(abs(d.x-3.)-1.45,d.y-6.);
        o=over(o,ink,edge(length(d)-11.,aa));
        o=over(o,violet,edge(bars,aa));
    }else if(mode!=4 && !(mode==7 && age>.15)) {
        float s=f.pointer.z*1.45;
        float2 q=(p-pointer)/s;
        float a=f.pointer.w;
        q=float2(q.x*cos(a)-q.y*sin(a),q.x*sin(a)+q.y*cos(a));
        // A split nib, with a clipped blue index at the tail.
        float2 tip=float2(0,0),right=float2(19,12.5),base=float2(8.2,13.6),foot=float2(3.4,21.);
        float d=min(triangle(q,tip,right,base),triangle(q,tip,base,foot));
        o=over(o,ink,edge(d-1.65,aa/s));
        o=over(o,paper,edge(d+.05,aa/s));
        float mark=triangle(q,float2(3.1,4.4),float2(12.7,11.2),float2(6.6,11.75));
        o=over(o,q.y<8.?blue:pink,edge(mark,aa/s));
    }
    return o*f.extent.w;
}
