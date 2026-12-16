import SwiftUI
import UIKit

/// A preview of the actual drawing or the verified cell grid. No screen
/// permission, hidden window capture or thumbnail polling is needed.
struct SketchPreview:View {
    let picture:RemotePicture
    let compact:Bool
    @State private var enlarged=false
    @Environment(\.accessibilityReduceMotion) private var reduce
    private var aspect:CGFloat{CGFloat(picture.width)/CGFloat(picture.height)}
    var body:some View{
        if picture.valid,let decoded=UIImage(data:picture.png){
            let h:CGFloat=compact ? 125:190
            Button{enlarged=true}label:{
                Image(uiImage:decoded).resizable().interpolation(.none).scaledToFit()
                    .frame(maxWidth:aspect*h,maxHeight:h)
                    .clipShape(RoundedRectangle(cornerRadius:15))
                    .overlay(alignment:.bottomTrailing){
                        Image(systemName:"arrow.up.left.and.arrow.down.right")
                            .font(.caption.weight(.bold)).foregroundStyle(Color.white)
                            .frame(width:32,height:32)
                            .background(Ink.paper.opacity(0.78),in:Circle()).padding(9)
                    }
            }.buttonStyle(.plain)
                .accessibilityLabel("Enlarge "+picture.label)
                .accessibilityIdentifier("pilot.drawing")
                .transition(reduce ? .opacity:.scale(scale:0.98,anchor:.bottomLeading).combined(with:.opacity))
                .sheet(isPresented:$enlarged){
                    VStack(spacing:15){
                        HStack{
                            Text(picture.label).font(.title3.weight(.semibold))
                            Spacer()
                            Button("Done"){enlarged=false}.frame(minHeight:44)
                        }.padding(.horizontal,20)
                        ArtZoom(image:decoded).clipShape(RoundedRectangle(cornerRadius:14)).padding(.horizontal,12)
                        Text(picture.draft ? "Live sketch":"Pinch to zoom. Double tap to fit.")
                            .font(.callout).foregroundStyle(Ink.muted)
                    }.padding(.vertical).background(Ink.paper.ignoresSafeArea())
                        .presentationDragIndicator(.visible)
                }
        }
    }
}

private struct ArtZoom:UIViewRepresentable{
    let image:UIImage
    final class Focus: NSObject,UIScrollViewDelegate{
        let page=UIImageView()
        var shape=CGSize.zero
        func viewForZooming(in scrollView:UIScrollView)->UIView?{page}
        func scrollViewDidZoom(_ view:UIScrollView){
            let v=max(0,(view.bounds.height-page.frame.height)/2)
            let h=max(0,(view.bounds.width-page.frame.width)/2)
            view.contentInset = .init(top:v,left:h,bottom:v,right:h)
        }
        @objc func fit(_ g:UITapGestureRecognizer){
            guard let view=g.view as? UIScrollView else{return}
            if view.zoomScale>1.01{view.setZoomScale(1,animated:!UIAccessibility.isReduceMotionEnabled)}
            else{
                let pt=g.location(in:page)
                let size=CGSize(width:view.bounds.width/2.4,height:view.bounds.height/2.4)
                view.zoom(to:CGRect(x:pt.x-size.width/2,y:pt.y-size.height/2,width:size.width,height:size.height),animated:!UIAccessibility.isReduceMotionEnabled)
            }
        }
    }
    func makeCoordinator()->Focus{Focus()}
    func makeUIView(context:Context)->UIScrollView{
        let s=UIScrollView(),f=context.coordinator
        s.delegate=f;s.minimumZoomScale=1;s.maximumZoomScale=12
        s.contentInsetAdjustmentBehavior = .never
        f.page.layer.magnificationFilter = .nearest
        s.addSubview(f.page)
        let tap=UITapGestureRecognizer(target:f,action:#selector(Focus.fit(_:)))
        tap.numberOfTapsRequired=2;s.addGestureRecognizer(tap)
        return s
    }
    func updateUIView(_ s:UIScrollView,context:Context){
        let f=context.coordinator;f.page.image=image
        DispatchQueue.main.async{
            guard s.bounds.width>0,s.bounds.height>0,s.bounds.size != f.shape else{return}
            f.shape=s.bounds.size
            let fit=min(s.bounds.width/image.size.width,s.bounds.height/image.size.height)
            s.zoomScale=1
            f.page.frame=CGRect(origin:.zero,size:.init(width:fit*image.size.width,height:fit*image.size.height))
            s.contentSize=f.page.bounds.size;f.scrollViewDidZoom(s)
        }
    }
}
